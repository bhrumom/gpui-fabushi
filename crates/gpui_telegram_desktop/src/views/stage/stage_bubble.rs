//! Complete 1:1 Telegram Desktop Message Row & Bubble Renderer (`stage_bubble`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::cards::bot_assist_card::{
    BotAssistClickDraft, BotAssistLoginDraft, BotAssistLoginField, DomainApprovalPromptState,
    render_bot_assist_card,
};
use super::cards::models::{
    AgentPlanCardModel, AgentPlanStepStatus, DeliveryStatus, MessageContent, MessageDirection,
    MessageItemModel,
};
use super::cards_interactive::{
    InteractiveCardAction, render_call_card, render_dice_card, render_html_widget_card,
    render_inline_bot_keyboard, render_invoice_card, render_live_location_card,
    render_location_card, render_poll_card, render_story_card, render_todo_card, render_venue_card,
};
use super::cards_media::{
    DEFAULT_ALBUM_CARD_WIDTH, DEFAULT_ANIMATION_CARD_WIDTH, DEFAULT_MEDIA_CARD_WIDTH,
    MediaCardAction, render_album_mosaic_card, render_animation_card, render_audio_card,
    render_media_bubble_card, render_sticker_card, render_video_note_card,
    render_voice_waveform_card,
};
use super::document_contact_cards::{
    render_contact_card, render_document_card, render_webpage_preview_card,
};
use super::entities::{
    RichBlock, StyledSegment, parse_rich_blocks_cached, push_sanitized_no_breaks,
};
use super::entities_render::{
    RichTextAction, render_rich_message_body_with_selection, render_selectable_plain_text,
};
use super::history_element::{MSG_MAX_WIDTH, MSG_MIN_WIDTH, MSG_PHOTO_SIZE, MSG_PHOTO_SKIP};
use super::openbot_stage_chrome::{
    OpenBotStageIcon, normalize_fabushi_plush_spec, openbot_stage_icon,
};
use super::reactions::button::{ReactionKey, ReactionPill, sort_reaction_pills};
use super::rich_meta::{
    ContactMeta, DocumentMeta, MessageRichMeta, WebPageMeta, format_view_count,
    resolve_image_source,
};
use super::selectable_text::RichTextSelectionContext;
use super::stage_context_menu::{
    ContextMenuAction, ReactionOverlayLayout, ReactionOverlayMode, render_hover_reaction_overlay,
};
use crate::components::avatar::render_plush_bot_avatar;
use crate::components::grok_bot_avatar::{GrokPersonaState, render_grok_persona_avatar};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon};
use crate::views::app_shell::provider_reauth::{
    UnavailableBadgeTone, classify_provider_recovery, infer_subscription_kind,
};
use crate::views::openbot::conversation::compute_message_preview;
use crate::views::openbot::steps_and_trace::{
    AgentStepEntry, AgentStepKind, STEPS_MAX_HEIGHT, format_turn_duration, render_radial_progress,
};

/// Compact minimum bubble width in Apple Messages style so short messages like "好" / "OK"
/// hug tightly as sleek pills without altering `history_element::MSG_MIN_WIDTH` (`160.0`).
pub const APPLE_MSG_MIN_WIDTH: f32 = 38.0;
pub const APPLE_AVATAR_SIZE: f32 = 32.0;
pub const APPLE_AVATAR_SKIP: f32 = 36.0;
pub const OPENBOT_ENTRY_GAP_PX: f32 = 12.0;
pub const OPENBOT_GROUPED_GAP_PX: f32 = 4.0;
pub const OPENBOT_BUBBLE_RADIUS_OUTER_PX: f32 = 22.0;
pub const OPENBOT_BUBBLE_RADIUS_GROUPED_PX: f32 = 6.0;
pub const OPENBOT_ERROR_PRE_MAX_HEIGHT_PX: f32 = 160.0;
pub const OPENBOT_REPLY_QUOTE_BORDER_PX: f32 = 2.0;
pub const OPENBOT_REPLY_QUOTE_MAX_HEIGHT_PX: f32 = 60.0;
pub const OPENBOT_BESIDE_ACTIONS_RESERVE_PX: f32 = 120.0;

/// Structured hover-revealed timestamp & sent-status metadata for a message bubble.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverMessageTimeInfo {
    /// Localized date + clock time (e.g. `今天 09:05`, `昨天 21:30`, `12月5日 14:20`, or fallback `09:05`).
    pub primary_time: String,
    /// Optional concise secondary metadata (e.g. `已读`, `已发送 · 已编辑`, `1.2K 次浏览`).
    pub secondary_meta: Option<String>,
    /// True when an outgoing message failed to send so the status tints in danger red.
    pub is_failed: bool,
}

impl HoverMessageTimeInfo {
    pub fn is_empty(&self) -> bool {
        self.primary_time.is_empty() && self.secondary_meta.is_none()
    }
}

fn en_short_month_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

/// Formats rich localized sent-time and delivery metadata displayed when hovering over any message.
pub fn format_message_hover_time_info(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    is_outgoing: bool,
    now_local: chrono::DateTime<chrono::Local>,
    lang_id: &str,
) -> HoverMessageTimeInfo {
    use chrono::{Datelike, Timelike};

    let is_zh = lang_id.starts_with("zh");
    let raw_unix = meta.map(|m| m.timestamp_unix).filter(|&v| v > 0);
    let primary_time = if let Some(ts) = raw_unix {
        let dt_utc = if ts >= 10_000_000_000 {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ts)
        } else {
            chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        };
        if let Some(dt) = dt_utc.map(|d| d.with_timezone(&chrono::Local)) {
            let dt_date = dt.date_naive();
            let now_date = now_local.date_naive();
            let hh = dt.hour();
            let mm = dt.minute();
            if dt_date == now_date {
                if is_zh {
                    format!("今天 {:02}:{:02}", hh, mm)
                } else {
                    format!("Today {:02}:{:02}", hh, mm)
                }
            } else if now_date.pred_opt() == Some(dt_date) {
                if is_zh {
                    format!("昨天 {:02}:{:02}", hh, mm)
                } else {
                    format!("Yesterday {:02}:{:02}", hh, mm)
                }
            } else if dt_date.year() == now_date.year() {
                if is_zh {
                    format!("{}月{}日 {:02}:{:02}", dt.month(), dt.day(), hh, mm)
                } else {
                    format!(
                        "{} {}, {:02}:{:02}",
                        en_short_month_name(dt.month()),
                        dt.day(),
                        hh,
                        mm
                    )
                }
            } else if is_zh {
                format!(
                    "{}/{:02}/{:02} {:02}:{:02}",
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    hh,
                    mm
                )
            } else {
                format!(
                    "{}-{:02}-{:02} {:02}:{:02}",
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    hh,
                    mm
                )
            }
        } else {
            msg.timestamp.trim().to_string()
        }
    } else {
        msg.timestamp.trim().to_string()
    };

    let mut parts: Vec<String> = Vec::new();
    let is_failed = is_outgoing && msg.delivery_status == DeliveryStatus::Failed;
    if is_outgoing && !msg.is_local_only() {
        let status_txt = match msg.delivery_status {
            DeliveryStatus::Sending => tr_str(lang_id, "发送中", "Sending"),
            DeliveryStatus::Sent => tr_str(lang_id, "已发送", "Sent"),
            DeliveryStatus::Read => tr_str(lang_id, "已读", "Read"),
            DeliveryStatus::Failed => tr_str(lang_id, "发送失败", "Failed"),
        };
        parts.push(status_txt.to_string());
    }

    let is_edited = matches!(
        msg.content,
        MessageContent::Text {
            is_edited: true,
            ..
        }
    ) || meta.and_then(|m| m.edit_date.as_ref()).is_some();
    if is_edited {
        let edit_clock = meta
            .and_then(|m| m.edit_date.as_deref())
            .map(str::trim)
            .filter(|s| s.contains(':'));
        let edit_txt = match edit_clock {
            Some(clock) if is_zh => format!("已编辑 {clock}"),
            Some(clock) => format!("Edited {clock}"),
            None if is_zh => "已编辑".to_string(),
            None => "Edited".to_string(),
        };
        parts.push(edit_txt);
    }

    if let Some(vc) = meta.and_then(|m| m.views_count) {
        if is_zh {
            parts.push(format!("{} 次浏览", format_view_count(vc)));
        } else {
            parts.push(format!("{} views", format_view_count(vc)));
        }
    }

    if meta.is_some_and(|m| m.is_silent) {
        parts.push(tr_str(lang_id, "静音", "Silent").to_string());
    }

    let secondary_meta = (!parts.is_empty()).then(|| parts.join(" · "));
    HoverMessageTimeInfo {
        primary_time,
        secondary_meta,
        is_failed,
    }
}

/// Single-source-of-truth error drawer button label (`"Show error"` / `"Hide error"`).
pub fn openbot_error_drawer_btn_label(expanded: bool, lang_id: &str) -> &'static str {
    if expanded {
        tr_str(lang_id, "隐藏错误详情", "Hide error")
    } else {
        tr_str(lang_id, "显示错误详情", "Show error")
    }
}

/// Single-source-of-truth layout snapshot for OpenBot 1:1 chat message bubbles (`UI-F10`).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotBubbleLayoutSnapshot {
    pub author: &'static str,
    pub entry_gap_px: f32,
    pub grouped_gap_px: f32,
    pub bg_hex: String,
    pub resolved_text_hex: String,
    pub uses_legacy_blue: bool,
    pub radius_outer_px: f32,
    pub radius_grouped_px: f32,
    pub actions_beside: bool,
    pub actions_opacity_rest: f32,
    pub time_opacity_rest: f32,
    pub time_opacity_hover: f32,
    pub actions_opacity_hover: f32,
    pub structured_error_quarantined: bool,
    pub contains_raw_json_wall: bool,
    pub error_drawer_open: bool,
    pub error_drawer_btn_label: &'static str,
    pub error_pre_max_height_px: f32,
    pub wide_table_or_code: bool,
    pub pending_error_retry: bool,
}

pub fn compute_openbot_bubble_layout(
    msg: &MessageItemModel,
    _group: BubbleGroupLayout,
    _is_row_hovered: bool,
    error_expanded: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> OpenBotBubbleLayoutSnapshot {
    let is_outgoing = msg.direction == MessageDirection::Outgoing;
    let bg_u32 = if is_outgoing {
        palette.msg_out_bg
    } else {
        palette.msg_in_bg
    };
    let fg_u32 = if is_outgoing {
        palette.msg_out_fg
    } else {
        palette.text_primary
    };
    let bg_hex = format!("#{:06x}", bg_u32 & 0x00FF_FFFF);
    let resolved_text_hex = format!("#{:06x}", fg_u32 & 0x00FF_FFFF);
    let uses_legacy_blue = bg_u32 == 0x3390EC;
    let raw_text = match &msg.content {
        MessageContent::Text { text, .. } => text.as_str(),
        _ => "",
    };
    let structured_error = if !is_outgoing {
        extract_structured_error_payload(raw_text)
    } else {
        None
    };
    let structured_error_quarantined = structured_error.is_some();
    let contains_raw_json_wall = if structured_error_quarantined {
        false
    } else {
        let trimmed = raw_text.trim();
        trimmed.starts_with("{\"error\"") || trimmed.contains("\"stack_trace\"")
    };
    let wide_table_or_code =
        raw_text.contains("```") || (raw_text.contains('|') && raw_text.contains("---"));
    let pending_error_retry = is_outgoing && msg.delivery_status == DeliveryStatus::Failed;

    OpenBotBubbleLayoutSnapshot {
        author: if is_outgoing { "user" } else { "assistant" },
        entry_gap_px: OPENBOT_ENTRY_GAP_PX,
        grouped_gap_px: OPENBOT_GROUPED_GAP_PX,
        bg_hex,
        resolved_text_hex,
        uses_legacy_blue,
        radius_outer_px: OPENBOT_BUBBLE_RADIUS_OUTER_PX,
        radius_grouped_px: OPENBOT_BUBBLE_RADIUS_GROUPED_PX,
        actions_beside: palette.is_apple_style(),
        actions_opacity_rest: 0.0,
        time_opacity_rest: 0.0,
        time_opacity_hover: 1.0,
        actions_opacity_hover: 1.0,
        structured_error_quarantined,
        contains_raw_json_wall,
        error_drawer_open: error_expanded,
        error_drawer_btn_label: openbot_error_drawer_btn_label(error_expanded, lang_id),
        error_pre_max_height_px: OPENBOT_ERROR_PRE_MAX_HEIGHT_PX,
        wide_table_or_code,
        pending_error_retry,
    }
}

/// Single-source-of-truth layout snapshot for multi-author OpenBot group (Channel) messages (`UI-F11`).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotGroupMessageLayout {
    pub show_author: bool,
    pub bubble_style: &'static str,
    pub author_gutter_px: f32,
    pub author_avatar_px: f32,
    pub author_avatar_clickable: bool,
    pub author_name_clickable: bool,
    pub author_label: String,
    pub author_name_color: String,
    pub consecutive_header_collapsed: bool,
}

pub fn compute_group_message_layout(
    messages: &[MessageItemModel],
    idx: usize,
    sender_hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    sender_color_override: Option<&str>,
) -> OpenBotGroupMessageLayout {
    let Some(msg) = messages.get(idx) else {
        return OpenBotGroupMessageLayout {
            show_author: true,
            bubble_style: "classic",
            author_gutter_px: APPLE_AVATAR_SKIP,
            author_avatar_px: APPLE_AVATAR_SIZE,
            author_avatar_clickable: false,
            author_name_clickable: false,
            author_label: crate::views::openbot::channel_view::UNAVAILABLE_CHANNEL_AUTHOR_LABEL
                .to_string(),
            author_name_color: fabushi_ui_specs::contracts::avatar::avatar_head_color(
                "unavailable",
                sender_hue,
                sender_color_override,
            ),
            consecutive_header_collapsed: false,
        };
    };
    let (attached_prev, _) = crate::views::conversation_stage::compute_attachment(messages, idx);
    let is_outgoing = msg.direction == MessageDirection::Outgoing;
    let author_label =
        crate::views::openbot::channel_view::resolve_channel_author_label(Some(&msg.sender_name))
            .to_string();
    let seed = if msg.sender_name.is_empty() {
        format!("sender-{}", msg.sender_id)
    } else {
        msg.sender_name.clone()
    };
    let author_name_color = fabushi_ui_specs::contracts::avatar::avatar_head_color(
        &seed,
        sender_hue,
        sender_color_override,
    );
    OpenBotGroupMessageLayout {
        show_author: !is_outgoing,
        bubble_style: "classic",
        author_gutter_px: APPLE_AVATAR_SKIP,
        author_avatar_px: APPLE_AVATAR_SIZE,
        author_avatar_clickable: !is_outgoing && msg.sender_id > 0,
        author_name_clickable: !is_outgoing && msg.sender_id > 0,
        author_label,
        author_name_color,
        consecutive_header_collapsed: attached_prev,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BubbleGroupLayout {
    pub attached_to_prev: bool,
    pub attached_to_next: bool,
    pub show_sender_name: bool,
    pub show_bottom_avatar: bool,
    pub show_tail: bool,
    pub reserve_avatar_column: bool,
}

#[derive(Debug, Clone)]
pub enum BubbleUiAction {
    ClickReplyQuote(u64),
    ToggleReaction(u64, String),
    ToggleReactionPicker(u64),
    ToggleSelect(u64),
    OpenContextMenu(u64, Point<Pixels>),
    OpenLinkContextMenu(u64, String, Point<Pixels>),
    SetHover(Option<u64>),
    SetBubbleHover(u64, bool),
    SetBubbleGutterHover(u64, bool),
    SetActionRowHover(u64, bool),
    SetReactionBarHover(u64, bool),
    SetReactionBridgeHover(u64, bool),
    StartBubbleTextSelection(u64, Point<Pixels>, bool),
    Media(MediaCardAction),
    Interactive(InteractiveCardAction),
    Context(ContextMenuAction),
    RichText(RichTextAction),
    DownloadDoc(u64, String, String),
    OpenContact(u64),
    OpenWebUrl(String),
    OpenInstantView(String, String),
    // Additive M3 OpenBot actions (UI-F10 / UI-F11)
    ToggleErrorDetails(u64),
    ToggleAgentSteps(u64),
    OpenTurnTrace(u64),
    TogglePlanCard(u64),
    ToggleLongMessage(u64),
    CopyMessageText(u64),
    CopyRawText(String),
    OpenSenderDm {
        user_id: u64,
        sender_name: String,
    },
    RetryFailedMessage(u64),
    // Provider auth / availability recovery actions directly inside error step cards
    ReauthenticateProvider {
        provider_id: String,
        kind_hint: Option<String>,
    },
    RefreshAndActivateProvider(String),
    RefreshAiProviders,
    OpenAiProvidersSettings(Option<String>),
    // M4 messaging actions
    OpenReactionVoters(u64, Option<String>),
    ClickViaBot(Option<i64>, String),
    OpenPostComments(u64),
}

/// Optional OpenBot-specific per-row context passed into `render_message_row_openbot`.
#[derive(Clone, Copy, Default)]
pub struct OpenBotBubbleExtra<'a> {
    pub is_group_chat: bool,
    pub is_direct_human: bool,
    pub sender_hue_name: Option<&'a str>,
    pub sender_is_bot: bool,
    /// Optional canonical cloud bot avatar spec `(agent_id_seed, avatar_shape, avatar_color)`.
    pub sender_avatar_spec: Option<(&'a str, &'a str, &'a str)>,
    pub error_expanded: bool,
    pub steps_expanded: bool,
    pub long_expanded: bool,
    pub turn_steps: &'a [AgentStepEntry],
    pub turn_duration_ms: Option<u64>,
    pub has_turn_trace: bool,
    pub text_selection: Option<&'a RichTextSelectionContext>,
    pub pending_callback_buttons: Option<&'a HashSet<(u64, String)>>,
}

/// Parsed provider / tool / raw JSON error payload rendered as a collapsible OpenBot failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredErrorCard {
    pub summary_title: String,
    pub concise_reason: String,
    pub raw_payload: String,
    pub leading_context: Option<String>,
    pub is_json: bool,
    pub is_provider_error: bool,
    pub is_provider_auth_error: bool,
    pub failed_provider_id: Option<String>,
    pub failed_provider_kind: Option<String>,
    pub unavailable_code: Option<String>,
}

fn make_row_height_probe_canvas(
    msg_id: u64,
    probe: Rc<RefCell<HashMap<u64, f32>>>,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| {
            let h = f32::from(bounds.size.height);
            if h > 1.0 {
                probe.borrow_mut().insert(msg_id, h);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

const MAX_SHAPED_LINE_WIDTH_CACHE: usize = 512;
const MAX_BUBBLE_WIDTH_CACHE: usize = 1024;

struct BoundedLruMap<K, V> {
    entries: HashMap<K, (V, u64)>,
    tick: u64,
    cap: usize,
}

impl<K: Eq + std::hash::Hash + Copy, V: Copy> BoundedLruMap<K, V> {
    fn with_capacity(cap: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(cap.min(256)),
            tick: 0,
            cap,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let next_tick = self.tick.wrapping_add(1);
        if let Some((val, last_used)) = self.entries.get_mut(key) {
            *last_used = next_tick;
            let out = *val;
            self.tick = next_tick;
            Some(out)
        } else {
            None
        }
    }

    fn insert(&mut self, key: K, val: V) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if self.entries.len() >= self.cap && !self.entries.contains_key(&key) {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(&k, _)| k)
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key, (val, tick));
    }
}

fn measure_single_line_width_px(
    text: &str,
    font_px: f32,
    weight: FontWeight,
    window: &Window,
) -> f32 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    if text.is_empty() {
        return 0.0;
    }
    let style = window.text_style();
    let cache_key = {
        let mut h = DefaultHasher::new();
        style.font_family.as_ref().hash(&mut h);
        text.hash(&mut h);
        (h.finish(), text.len(), font_px.to_bits(), weight.0.to_bits())
    };
    thread_local! {
        static SINGLE_LINE_WIDTH_CACHE: RefCell<BoundedLruMap<(u64, usize, u32, u32), f32>> =
            RefCell::new(BoundedLruMap::with_capacity(MAX_SHAPED_LINE_WIDTH_CACHE));
    }
    if let Some(cached) = SINGLE_LINE_WIDTH_CACHE.with(|c| c.borrow_mut().get(&cache_key)) {
        return cached;
    }

    let mut clean = String::new();
    push_sanitized_no_breaks(&mut clean, text);
    let width = if clean.is_empty() {
        0.0
    } else {
        let mut run_style = style;
        run_style.font_weight = weight;
        let run = run_style.to_run(clean.len());
        let shaped = window.text_system().shape_line(
            SharedString::from(clean),
            px(font_px),
            &[run],
            None,
        );
        f32::from(shaped.width).ceil()
    };
    SINGLE_LINE_WIDTH_CACHE.with(|c| c.borrow_mut().insert(cache_key, width));
    width
}

fn measure_rich_line_width_px(
    segs: &[StyledSegment],
    font_px: f32,
    default_weight: FontWeight,
    revealed_spoilers: &HashSet<(u64, usize)>,
    msg_id: u64,
    window: &Window,
) -> f32 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    if segs.is_empty() {
        return 0.0;
    }
    let base_style = window.text_style();
    let cache_key = {
        let mut h = DefaultHasher::new();
        base_style.font_family.as_ref().hash(&mut h);
        for (seg_idx, seg) in segs.iter().enumerate() {
            seg.flags.bold.hash(&mut h);
            seg.flags.italic.hash(&mut h);
            seg.flags.code.hash(&mut h);
            seg.flags.spoiler.hash(&mut h);
            if seg.flags.spoiler {
                let sid = seg.spoiler_id.unwrap_or(seg_idx);
                let revealed = revealed_spoilers.contains(&(msg_id, sid));
                revealed.hash(&mut h);
                if revealed {
                    seg.text.hash(&mut h);
                } else {
                    seg.text.chars().count().clamp(4, 18).hash(&mut h);
                }
            } else {
                seg.text.hash(&mut h);
            }
        }
        (
            h.finish(),
            segs.len(),
            font_px.to_bits(),
            default_weight.0.to_bits(),
        )
    };
    thread_local! {
        static RICH_LINE_WIDTH_CACHE: RefCell<BoundedLruMap<(u64, usize, u32, u32), f32>> =
            RefCell::new(BoundedLruMap::with_capacity(MAX_SHAPED_LINE_WIDTH_CACHE));
    }
    if let Some(cached) = RICH_LINE_WIDTH_CACHE.with(|c| c.borrow_mut().get(&cache_key)) {
        return cached;
    }

    let mut full = String::new();
    let mut runs = Vec::new();
    for (seg_idx, seg) in segs.iter().enumerate() {
        let start = full.len();
        if seg.flags.spoiler {
            let sid = seg.spoiler_id.unwrap_or(seg_idx);
            if revealed_spoilers.contains(&(msg_id, sid)) {
                push_sanitized_no_breaks(&mut full, &seg.text);
            } else {
                let mask_len = seg.text.chars().count().clamp(4, 18);
                for _ in 0..mask_len {
                    full.push('░');
                }
            }
        } else if seg.flags.code {
            let mut clean = String::new();
            push_sanitized_no_breaks(&mut clean, &seg.text);
            if !clean.is_empty() {
                full.push(' ');
                full.push_str(&clean);
                full.push(' ');
            }
        } else {
            push_sanitized_no_breaks(&mut full, &seg.text);
        }
        let seg_len = full.len() - start;
        if seg_len > 0 {
            let mut style = base_style.clone();
            style.font_weight = if seg.flags.bold {
                FontWeight::BOLD
            } else if seg.flags.code && default_weight == FontWeight::NORMAL {
                FontWeight::MEDIUM
            } else {
                default_weight
            };
            if seg.flags.italic {
                style.font_style = FontStyle::Italic;
            }
            runs.push(style.to_run(seg_len));
        }
    }
    let width = if full.is_empty() || runs.is_empty() {
        0.0
    } else {
        let shaped = window.text_system().shape_line(
            SharedString::from(full),
            px(font_px),
            &runs,
            None,
        );
        f32::from(shaped.width).ceil()
    };
    RICH_LINE_WIDTH_CACHE.with(|c| c.borrow_mut().insert(cache_key, width));
    width
}

/// Computes `(inner_content_width, outer_bubble_width)` for media/album/animation/document bubbles.
///
/// GPUI's Taffy flex column layout measures wrapped caption text against `min_w` whenever the
/// enclosing bubble lacks a definite `w(...)`. Without an explicit bubble width, a 340px photo
/// with a short CJK caption is measured at `APPLE_MSG_MIN_WIDTH` (~38px, 1 char per line),
/// reserving ~450-500px of empty blank height underneath the rendered caption.
pub(crate) fn compute_media_definite_widths(
    content: &MessageContent,
    meta: Option<&MessageRichMeta>,
    is_apple_fullbleed_media: bool,
    is_apple: bool,
    scaled_classic_h_pad_one_side: f32,
    eff_max_w: f32,
) -> Option<(f32, f32)> {
    let h_pad = if is_apple_fullbleed_media {
        0.0
    } else if is_apple {
        24.0
    } else {
        scaled_classic_h_pad_one_side * 2.0
    };
    let max_inner = (eff_max_w - h_pad).max(160.0);

    if meta.is_some_and(|m| m.document.is_some()) {
        let inner_w = 320.0_f32.min(max_inner).max(220.0_f32.min(max_inner));
        return Some((inner_w, (inner_w + h_pad).min(eff_max_w).max(inner_w)));
    }
    if meta.is_some_and(|m| m.contact.is_some()) {
        return None;
    }

    let base_w = match content {
        MessageContent::Media { .. } => DEFAULT_MEDIA_CARD_WIDTH,
        MessageContent::Album { .. } => DEFAULT_ALBUM_CARD_WIDTH,
        MessageContent::Animation { .. } => DEFAULT_ANIMATION_CARD_WIDTH,
        MessageContent::Document { .. } => 320.0,
        _ => return None,
    };
    let inner_w = base_w.min(max_inner).clamp(160.0, 410.0);
    let bubble_w = (inner_w + h_pad).min(eff_max_w).max(inner_w);
    Some((inner_w, bubble_w))
}

#[allow(clippy::too_many_arguments)]
fn compute_definite_bubble_width(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    group: BubbleGroupLayout,
    is_outgoing: bool,
    revealed_spoilers: &HashSet<(u64, usize)>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    eff_min_w: f32,
    eff_max_w: f32,
    window: &Window,
) -> Option<f32> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    if meta.is_some_and(|m| m.contact.is_some() || m.document.is_some()) {
        return None;
    }
    match &msg.content {
        MessageContent::Text { .. } | MessageContent::BotKeyboard { .. } => {}
        _ => return None,
    }

    let is_apple = palette.is_apple_style();
    let font_px = palette.scaled_px(palette.font_size_px as f32);
    let content_hash = {
        let mut h = DefaultHasher::new();
        match &msg.content {
            MessageContent::Text { text, is_edited } => {
                0u8.hash(&mut h);
                text.len().hash(&mut h);
                text.hash(&mut h);
                is_edited.hash(&mut h);
            }
            MessageContent::BotKeyboard { rows } => {
                1u8.hash(&mut h);
                rows.len().hash(&mut h);
                for row in rows {
                    row.len().hash(&mut h);
                    for btn in row {
                        btn.text.hash(&mut h);
                    }
                }
            }
            _ => {}
        }
        if let Some(ref reply) = msg.reply_to {
            reply.sender_name.hash(&mut h);
            reply.snippet.hash(&mut h);
        }
        if let Some(ref kb) = msg.bot_keyboard {
            kb.len().hash(&mut h);
            for row in kb {
                for btn in row {
                    btn.text.hash(&mut h);
                }
            }
        }
        if let Some(m) = meta {
            if let Some(ref fwd) = m.forward_from {
                fwd.sender_name.hash(&mut h);
            }
            m.entities.hash(&mut h);
        }
        h.finish()
    };
    let flags_hash = {
        let mut h = DefaultHasher::new();
        msg.timestamp.hash(&mut h);
        if group.show_sender_name && !is_outgoing {
            msg.sender_name.hash(&mut h);
        }
        group.show_sender_name.hash(&mut h);
        is_outgoing.hash(&mut h);
        is_apple.hash(&mut h);
        lang_id.starts_with("zh").hash(&mut h);
        palette.scaled_px(10.5).to_bits().hash(&mut h);
        eff_min_w.to_bits().hash(&mut h);
        msg.reactions.len().hash(&mut h);
        if let Some(m) = meta {
            m.webpage.is_some().hash(&mut h);
            m.show_translation.hash(&mut h);
            m.edit_date.is_some().hash(&mut h);
            m.views_count.hash(&mut h);
        }
        let mut spoiler_count = 0u32;
        let mut spoiler_xor = 0u64;
        for &(mid, sid) in revealed_spoilers {
            if mid == msg.id {
                spoiler_count = spoiler_count.saturating_add(1);
                spoiler_xor ^= (sid as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
        }
        spoiler_count.hash(&mut h);
        spoiler_xor.hash(&mut h);
        h.finish()
    };
    let cache_key = (
        msg.id,
        content_hash,
        font_px.to_bits(),
        eff_max_w.to_bits(),
        flags_hash,
    );

    thread_local! {
        static BUBBLE_WIDTH_CACHE: RefCell<BoundedLruMap<(u64, u64, u32, u32, u64), Option<f32>>> =
            RefCell::new(BoundedLruMap::with_capacity(MAX_BUBBLE_WIDTH_CACHE));
    }
    if let Some(cached) = BUBBLE_WIDTH_CACHE.with(|c| c.borrow_mut().get(&cache_key)) {
        return cached;
    }

    let computed = compute_definite_bubble_width_uncached(
        msg,
        meta,
        group,
        is_outgoing,
        revealed_spoilers,
        palette,
        lang_id,
        eff_min_w,
        eff_max_w,
        window,
    );
    BUBBLE_WIDTH_CACHE.with(|c| c.borrow_mut().insert(cache_key, computed));
    computed
}

#[allow(clippy::too_many_arguments)]
fn compute_definite_bubble_width_uncached(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    group: BubbleGroupLayout,
    is_outgoing: bool,
    revealed_spoilers: &HashSet<(u64, usize)>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    eff_min_w: f32,
    eff_max_w: f32,
    window: &Window,
) -> Option<f32> {
    let is_apple = palette.is_apple_style();
    let pad_base = if is_apple { 26.0 } else { 22.0 };
    let horiz_pad = palette.scaled_px(pad_base) + if is_apple { 4.0 } else { 6.0 };
    let mut needed_w = eff_min_w;

    let is_zh = lang_id.starts_with("zh");
    if !is_apple {
        let meta_font = palette.scaled_px(10.5);
        let is_edited = matches!(
            msg.content,
            MessageContent::Text {
                is_edited: true,
                ..
            }
        ) || meta.and_then(|m| m.edit_date.as_ref()).is_some();
        let views = meta.and_then(|m| m.views_count);
        let mut meta_w =
            measure_single_line_width_px(&msg.timestamp, meta_font, FontWeight::NORMAL, window)
                + horiz_pad
                + 6.0;
        if is_outgoing {
            meta_w += palette.scaled_px(18.0);
        }
        if is_edited {
            let elabel = if is_zh { "已编辑" } else { "edited" };
            meta_w += measure_single_line_width_px(elabel, meta_font, FontWeight::NORMAL, window)
                + palette.scaled_px(5.0);
        }
        if let Some(vc) = views {
            let vlabel = if is_zh {
                format!("{} 次浏览", format_view_count(vc))
            } else {
                format!("{} views", format_view_count(vc))
            };
            meta_w += measure_single_line_width_px(&vlabel, meta_font, FontWeight::NORMAL, window)
                + palette.scaled_px(5.0);
        }
        needed_w = needed_w.max(meta_w);

        if group.show_sender_name && !is_outgoing {
            needed_w = needed_w.max(
                measure_single_line_width_px(&msg.sender_name, 12.0, FontWeight::BOLD, window)
                    + horiz_pad,
            );
        }
    }
    if let Some(fwd) = meta.and_then(|m| m.forward_from.as_ref()) {
        let fwd_label = if is_zh {
            format!("转发自 {}", fwd.sender_name)
        } else {
            format!("Forwarded from {}", fwd.sender_name)
        };
        let fwd_w = measure_single_line_width_px(
            &fwd_label,
            palette.scaled_px(11.5),
            FontWeight::SEMIBOLD,
            window,
        ) + palette.scaled_px(16.0)
            + horiz_pad;
        needed_w = needed_w.max(fwd_w);
    }
    if let Some(reply) = &msg.reply_to {
        let reply_font = if is_apple { 13.0 } else { 11.5 };
        let reply_w = measure_single_line_width_px(
            &reply.sender_name,
            reply_font,
            if is_apple {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::BOLD
            },
            window,
        )
        .max(measure_single_line_width_px(
            &reply.snippet,
            reply_font,
            FontWeight::NORMAL,
            window,
        )) + 20.0
            + horiz_pad;
        needed_w = needed_w.max(reply_w);
    }
    if !is_apple && !msg.reactions.is_empty() {
        let rx_w = (msg.reactions.len() as f32) * 52.0 + horiz_pad;
        needed_w = needed_w.max(rx_w);
    }

    let kb_rows_opt = match &msg.content {
        MessageContent::BotKeyboard { rows } => Some(rows.as_slice()),
        _ => msg.bot_keyboard.as_deref(),
    };
    if let Some(kb_rows) = kb_rows_opt {
        for r in kb_rows {
            if r.is_empty() {
                continue;
            }
            let row_sum: f32 = r
                .iter()
                .map(|btn| {
                    measure_single_line_width_px(&btn.text, 12.0, FontWeight::SEMIBOLD, window)
                        + 28.0
                })
                .sum::<f32>()
                + ((r.len().saturating_sub(1)) as f32 * 4.0);
            needed_w = needed_w.max(row_sum);
            if needed_w >= eff_max_w {
                return Some(eff_max_w);
            }
        }
    }

    if let MessageContent::Text { text, .. } = &msg.content {
        if meta.is_some_and(|m| m.webpage.is_some() || m.show_translation) {
            return Some(eff_max_w);
        }
        let explicit_entities = meta.map(|m| m.entities.as_slice()).unwrap_or(&[]);
        let blocks = parse_rich_blocks_cached(text, explicit_entities);
        let font_px = palette.scaled_px(palette.font_size_px as f32);
        let q_font = if is_apple {
            font_px
        } else {
            palette.scaled_px((palette.font_size_px as f32 - 0.5).max(12.0))
        };

        for block in blocks.iter() {
            match block {
                RichBlock::PreCode { .. } | RichBlock::Divider | RichBlock::Table { .. } => {
                    return Some(eff_max_w);
                }
                RichBlock::Paragraph(segs) => {
                    let line_w = measure_rich_line_width_px(
                        segs,
                        font_px,
                        FontWeight::NORMAL,
                        revealed_spoilers,
                        msg.id,
                        window,
                    ) + horiz_pad;
                    needed_w = needed_w.max(line_w);
                }
                RichBlock::Heading { level, segments } => {
                    let (h_px, h_weight) = if is_apple {
                        let px_val = match level {
                            1 => (font_px + 3.0).round(),
                            2 => (font_px + 1.0).round(),
                            _ => font_px,
                        };
                        (px_val, FontWeight::SEMIBOLD)
                    } else {
                        let scale = match level {
                            1 => 1.24,
                            2 => 1.16,
                            3 => 1.09,
                            _ => 1.03,
                        };
                        ((font_px * scale).round(), FontWeight::BOLD)
                    };
                    let line_w = measure_rich_line_width_px(
                        segments,
                        h_px,
                        h_weight,
                        revealed_spoilers,
                        msg.id,
                        window,
                    ) + horiz_pad;
                    needed_w = needed_w.max(line_w);
                }
                RichBlock::ListItem {
                    bullet,
                    indent,
                    segments,
                } => {
                    let b_w =
                        measure_single_line_width_px(bullet, font_px, FontWeight::SEMIBOLD, window);
                    let s_w = measure_rich_line_width_px(
                        segments,
                        font_px,
                        FontWeight::NORMAL,
                        revealed_spoilers,
                        msg.id,
                        window,
                    );
                    let line_w = ((*indent as f32) * 12.0) + b_w + 6.0 + s_w + horiz_pad + 4.0;
                    needed_w = needed_w.max(line_w);
                }
                RichBlock::Blockquote {
                    lines,
                    collapsed_default,
                    ..
                } => {
                    let can_collapse = lines.len() > 4;
                    let extra = palette.scaled_px(22.0) + if can_collapse { 20.0 } else { 0.0 };
                    let visible = if *collapsed_default && can_collapse {
                        &lines[..4]
                    } else {
                        &lines[..]
                    };
                    for q_line in visible {
                        let line_w = measure_rich_line_width_px(
                            q_line,
                            q_font,
                            FontWeight::NORMAL,
                            revealed_spoilers,
                            msg.id,
                            window,
                        ) + extra
                            + horiz_pad;
                        needed_w = needed_w.max(line_w);
                        if needed_w >= eff_max_w {
                            return Some(eff_max_w);
                        }
                    }
                }
            }
            if needed_w >= eff_max_w {
                return Some(eff_max_w);
            }
        }
    }

    Some(needed_w.clamp(eff_min_w, eff_max_w).ceil())
}

#[derive(Clone, Copy)]
pub struct BotAssistRenderContext<'a> {
    pub login_drafts: &'a HashMap<String, BotAssistLoginDraft>,
    pub click_drafts: &'a HashMap<String, BotAssistClickDraft>,
    pub domain_prompts: &'a HashMap<String, DomainApprovalPromptState>,
    pub active_field: Option<&'a (String, BotAssistLoginField)>,
    pub ime_preedit: Option<&'a str>,
    pub agent_name: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_message_row_1to1<V: 'static>(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    active_fabushi_bot: Option<&FabushiBotSummaryDto>,
    group: BubbleGroupLayout,
    stage_w: f32,
    is_selected: bool,
    has_any_selection: bool,
    reaction_overlay_mode: Option<ReactionOverlayMode>,
    reaction_overlay_layout: ReactionOverlayLayout,
    bubble_widths_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    bubble_bounds_probe: Option<Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>>,
    row_heights_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    highlight_alpha: f32,
    is_unread_anchor: bool,
    date_divider_label: Option<&str>,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    bot_assist: Option<BotAssistRenderContext<'_>>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    window: &Window,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_message_row_apple(
        msg,
        meta,
        active_fabushi_bot,
        group,
        stage_w,
        is_selected,
        has_any_selection,
        false,
        false,
        reaction_overlay_mode,
        reaction_overlay_layout,
        bubble_widths_probe,
        bubble_bounds_probe,
        row_heights_probe,
        highlight_alpha,
        is_unread_anchor,
        date_divider_label,
        revealed_spoilers,
        expanded_quotes,
        copied_code_msg,
        bot_assist,
        palette,
        lang_id,
        window,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_message_row_apple<V: 'static>(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    active_fabushi_bot: Option<&FabushiBotSummaryDto>,
    group: BubbleGroupLayout,
    stage_w: f32,
    is_selected: bool,
    has_any_selection: bool,
    is_last_outgoing: bool,
    is_row_hovered: bool,
    reaction_overlay_mode: Option<ReactionOverlayMode>,
    reaction_overlay_layout: ReactionOverlayLayout,
    bubble_widths_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    bubble_bounds_probe: Option<Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>>,
    row_heights_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    highlight_alpha: f32,
    is_unread_anchor: bool,
    date_divider_label: Option<&str>,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    bot_assist: Option<BotAssistRenderContext<'_>>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    window: &Window,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_message_row_openbot(
        msg,
        meta,
        active_fabushi_bot,
        group,
        stage_w,
        is_selected,
        has_any_selection,
        is_last_outgoing,
        is_row_hovered,
        reaction_overlay_mode,
        reaction_overlay_layout,
        bubble_widths_probe,
        bubble_bounds_probe,
        row_heights_probe,
        highlight_alpha,
        is_unread_anchor,
        date_divider_label,
        revealed_spoilers,
        expanded_quotes,
        copied_code_msg,
        bot_assist,
        OpenBotBubbleExtra::default(),
        palette,
        lang_id,
        window,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_message_row_openbot<V: 'static>(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    active_fabushi_bot: Option<&FabushiBotSummaryDto>,
    group: BubbleGroupLayout,
    stage_w: f32,
    is_selected: bool,
    has_any_selection: bool,
    is_last_outgoing: bool,
    is_row_hovered: bool,
    reaction_overlay_mode: Option<ReactionOverlayMode>,
    reaction_overlay_layout: ReactionOverlayLayout,
    bubble_widths_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    bubble_bounds_probe: Option<Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>>,
    row_heights_probe: Option<Rc<RefCell<HashMap<u64, f32>>>>,
    highlight_alpha: f32,
    is_unread_anchor: bool,
    date_divider_label: Option<&str>,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    bot_assist: Option<BotAssistRenderContext<'_>>,
    extra: OpenBotBubbleExtra<'_>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    window: &Window,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let msg_id = msg.id;
    let is_outgoing = msg.direction == MessageDirection::Outgoing;
    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();

    if let MessageContent::ContextCompactionMarker(marker) = &msg.content {
        let now_ms = crate::views::conversation_stage::stage_now_ms();
        return crate::views::openbot::render_context_compaction_marker(
            msg_id,
            marker,
            &msg.timestamp,
            now_ms,
            palette,
            lang_id,
        );
    }

    if let MessageContent::Service { text, .. } = &msg.content {
        if is_apple {
            let act_dm = on_action.clone();
            let sender_uid = msg.sender_id;
            let sender_name = msg.sender_name.clone();
            let has_agent_pill = sender_uid > 0
                && !sender_name.trim().is_empty()
                && (text.contains("Assigned")
                    || text.contains("分配")
                    || text.contains("转交")
                    || text.contains("joined")
                    || text.contains("加入")
                    || text.contains("asked")
                    || text.contains("已询问"));
            let pill_hover = ob.hover();
            return div()
                .id(SharedString::from(format!("svc-row-{}", msg_id)))
                .relative()
                .w_full()
                .py(px(10.0))
                .px(px(16.0))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .max_w(px(680.0))
                        .min_h(px(22.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(text.clone()),
                        )
                        .when(has_agent_pill, |el| {
                            let click_name = sender_name.clone();
                            el.child(
                                div()
                                    .id(SharedString::from(format!("svc-agent-pill-{}", msg_id)))
                                    .h(px(24.0))
                                    .px(px(7.0))
                                    .rounded_full()
                                    .bg(ob.bg_surface())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(move |s| s.bg(pill_hover))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            act_dm(
                                                this,
                                                BubbleUiAction::OpenSenderDm {
                                                    user_id: sender_uid,
                                                    sender_name: click_name.clone(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .child({
                                        let (seed, shape, color) = extra
                                            .sender_avatar_spec
                                            .map(|(s, sh, c)| {
                                                (
                                                    if s.trim().is_empty() {
                                                        sender_name.as_str()
                                                    } else {
                                                        s
                                                    },
                                                    (!sh.trim().is_empty()).then_some(sh),
                                                    (!c.trim().is_empty()).then_some(c),
                                                )
                                            })
                                            .unwrap_or((sender_name.as_str(), None, None));
                                        crate::components::avatar::render_canonical_bot_avatar(
                                            seed,
                                            shape,
                                            color,
                                            15.0,
                                            fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
                                            None,
                                            palette.mode.is_dark(),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_primary())
                                            .child(sender_name),
                                    ),
                            )
                        }),
                )
                .when_some(row_heights_probe, |el, probe| {
                    el.child(make_row_height_probe_canvas(msg_id, probe))
                })
                .into_any_element();
        }
        return div()
            .id(SharedString::from(format!("svc-row-{}", msg_id)))
            .relative()
            .w_full()
            .py(px(8.0))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(14.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(palette.service_pill_rgba())
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(palette.service_pill_fg))
                    .child(text.clone()),
            )
            .when_some(row_heights_probe, |el, probe| {
                el.child(make_row_height_probe_canvas(msg_id, probe))
            })
            .into_any_element();
    }

    let bubble_layout = compute_openbot_bubble_layout(
        msg,
        group,
        is_row_hovered,
        extra.error_expanded,
        palette,
        lang_id,
    );
    let is_apple_out = is_apple && is_outgoing;
    let eff_r = if is_apple {
        bubble_layout.radius_outer_px
    } else {
        palette.bubble_radius_px as f32
    };
    let r_lg = if is_apple {
        eff_r
    } else {
        palette.scaled_px(eff_r)
    };
    let r_sm = if is_apple {
        bubble_layout.radius_grouped_px
    } else {
        palette.scaled_px(4.0)
    };
    let (tl, tr, br, bl) = if is_outgoing {
        (
            r_lg,
            if group.attached_to_prev { r_sm } else { r_lg },
            if group.attached_to_next {
                r_sm
            } else if group.show_tail && !is_apple {
                2.0
            } else {
                r_lg
            },
            r_lg,
        )
    } else {
        (
            if group.attached_to_prev { r_sm } else { r_lg },
            r_lg,
            r_lg,
            if group.attached_to_next {
                r_sm
            } else if group.show_tail && !is_apple {
                2.0
            } else {
                r_lg
            },
        )
    };

    let is_local_bot_card = matches!(msg.content, MessageContent::LocalBotAssistCard(_));
    let is_browser_takeover_card = matches!(
        &msg.content,
        MessageContent::LocalBotAssistCard(c)
            if c.subagent_card.is_some()
                || matches!(
                    c.payload,
                    bot_browser::AssistCardPayload::BrowserLivePreview { .. }
                        | bot_browser::AssistCardPayload::ConnectorAction { .. }
                )
    );
    let is_agent_plan_card = matches!(msg.content, MessageContent::AgentPlanCard(_));
    let is_sticker_card = matches!(msg.content, MessageContent::Sticker { .. });
    let is_frameless_ui_card = is_agent_plan_card || is_browser_takeover_card || is_sticker_card;
    let structured_error = if is_apple && !is_outgoing {
        match &msg.content {
            MessageContent::Text { text, .. } => extract_structured_error_payload(text),
            _ => None,
        }
    } else {
        None
    };
    let is_apple_fullbleed_media = is_apple
        && !is_local_bot_card
        && !is_agent_plan_card
        && structured_error.is_none()
        && meta.map_or(true, |m| {
            m.document.is_none() && m.contact.is_none() && m.forward_from.is_none()
        })
        && msg.reply_to.is_none()
        && matches!(
            &msg.content,
            MessageContent::Media { .. }
                | MessageContent::Album { .. }
                | MessageContent::VideoNote { .. }
                | MessageContent::Animation { .. }
        );
    let is_apple_media_no_caption = is_apple_fullbleed_media
        && match &msg.content {
            MessageContent::Media { caption, .. }
            | MessageContent::Album { caption, .. }
            | MessageContent::Animation { caption, .. } => {
                caption.as_deref().map_or(true, |c| c.trim().is_empty())
            }
            MessageContent::VideoNote { .. } => true,
            _ => false,
        };

    let bubble_hex = if is_local_bot_card {
        if is_selected { 0x1E293B } else { 0x151922 }
    } else {
        match (is_outgoing, is_selected) {
            (true, true) => palette.msg_out_selected_bg,
            (true, false) => palette.msg_out_bg,
            (false, true) => palette.msg_in_selected_bg,
            (false, false) => palette.msg_in_bg,
        }
    };

    let eff_min_w = palette.scaled_px(if is_apple {
        APPLE_MSG_MIN_WIDTH
    } else {
        MSG_MIN_WIDTH
    });
    let avatar_skip = if !is_outgoing && group.reserve_avatar_column {
        if is_apple {
            compute_group_message_layout(std::slice::from_ref(msg), 0, None, None).author_gutter_px
        } else {
            MSG_PHOTO_SKIP
        }
    } else {
        0.0
    };
    let sel_skip = if has_any_selection { 32.0 } else { 0.0 };
    let stream_container_w = if is_apple && extra.is_direct_human {
        stage_w.min(760.0)
    } else if is_apple {
        stage_w.clamp(360.0, 1440.0)
    } else {
        stage_w
    };
    let avail_w = (stream_container_w - 32.0 - avatar_skip - sel_skip).max(eff_min_w);
    let beside_reserve = if is_apple && !has_any_selection {
        OPENBOT_BESIDE_ACTIONS_RESERVE_PX
    } else {
        0.0
    };
    let beside_avail_w = (avail_w - beside_reserve).max(eff_min_w);
    let eff_max_w = if is_apple {
        if extra.is_direct_human {
            (avail_w * 0.78)
                .min(560.0)
                .min(beside_avail_w)
                .max(eff_min_w)
        } else if is_outgoing {
            (avail_w * 0.72)
                .min(640.0)
                .min(beside_avail_w)
                .max(eff_min_w)
        } else {
            (avail_w * 0.80)
                .min(720.0)
                .min(beside_avail_w)
                .max(eff_min_w)
        }
    } else {
        let classic_avail = (stage_w - 24.0 - 32.0 - 56.0 - avatar_skip - sel_skip).max(eff_min_w);
        palette
            .scaled_px(MSG_MAX_WIDTH)
            .min(classic_avail)
            .max(eff_min_w)
    };
    let media_widths = compute_media_definite_widths(
        &msg.content,
        meta,
        is_apple_fullbleed_media,
        is_apple,
        palette.scaled_px(11.0),
        eff_max_w,
    );
    let media_inner_w = media_widths.map(|(inner, _)| inner).unwrap_or(eff_max_w);

    let body_el = if let Some(ref err_card) = structured_error {
        let err_el = render_structured_error_step_card(
            msg_id,
            err_card,
            extra.error_expanded,
            palette,
            lang_id,
            cx,
            on_action.clone(),
        );
        if let Some(ref leading_md) = err_card.leading_context {
            let mut leading_msg = msg.clone();
            let is_edited = matches!(
                msg.content,
                MessageContent::Text {
                    is_edited: true,
                    ..
                }
            );
            leading_msg.content = MessageContent::Text {
                text: leading_md.clone(),
                is_edited,
            };
            let leading_el = render_bubble_inner_content_ext(
                &leading_msg,
                meta,
                is_outgoing,
                extra.long_expanded,
                media_inner_w,
                revealed_spoilers,
                expanded_quotes,
                copied_code_msg,
                bot_assist,
                None,
                extra.pending_callback_buttons,
                palette,
                lang_id,
                cx,
                on_action.clone(),
            );
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(leading_el)
                .child(err_el)
                .into_any_element()
        } else {
            err_el
        }
    } else {
        render_bubble_inner_content_ext(
            msg,
            meta,
            is_outgoing,
            extra.long_expanded,
            media_inner_w,
            revealed_spoilers,
            expanded_quotes,
            copied_code_msg,
            bot_assist,
            extra.text_selection,
            extra.pending_callback_buttons,
            palette,
            lang_id,
            cx,
            on_action.clone(),
        )
    };

    let definite_w = if structured_error.is_some() {
        Some(eff_max_w.min(640.0).max(320.0))
    } else if is_browser_takeover_card {
        Some(eff_max_w.min(540.0).max(300.0))
    } else if is_agent_plan_card {
        Some(eff_max_w.min(480.0).max(280.0))
    } else if let Some((_, media_bubble_w)) = media_widths {
        Some(media_bubble_w)
    } else {
        compute_definite_bubble_width(
            msg,
            meta,
            group,
            is_outgoing,
            revealed_spoilers,
            palette,
            lang_id,
            eff_min_w,
            eff_max_w,
            window,
        )
    };

    let act_rclick = on_action.clone();
    let act_dbl = on_action.clone();
    let act_sel = on_action.clone();
    let act_hover = on_action.clone();
    let mut bubble = div()
        .id(SharedString::from(format!("bubble-{}", msg_id)))
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .when_some(definite_w, |el, bw| {
            el.w(px(bw)).min_w(px(bw)).max_w(px(bw))
        })
        .when(definite_w.is_none(), |el| {
            el.min_w(px(eff_min_w)).max_w(px(eff_max_w))
        })
        .when(
            is_apple_media_no_caption || structured_error.is_some() || is_frameless_ui_card,
            |el| el.px(px(0.0)).py(px(0.0)),
        )
        .when(
            is_apple_fullbleed_media && !is_apple_media_no_caption,
            |el| el.px(px(0.0)).pt(px(0.0)).pb(px(palette.scaled_px(8.0))),
        )
        .when(
            !is_apple_fullbleed_media && structured_error.is_none() && !is_frameless_ui_card,
            |el| {
                el.px(px(if is_apple {
                    12.0
                } else {
                    palette.scaled_px(11.0)
                }))
                .py(px(if is_apple {
                    8.0
                } else {
                    palette.scaled_px(7.0)
                }))
            },
        )
        .rounded_tl(px(tl))
        .rounded_tr(px(tr))
        .rounded_br(px(br))
        .rounded_bl(px(bl));

    bubble = if (is_apple_media_no_caption || structured_error.is_some() || is_frameless_ui_card)
        && !is_selected
    {
        bubble
    } else if is_apple && !is_local_bot_card {
        bubble
            .bg(rgb(bubble_hex))
            .when(!is_dark && !is_selected && !is_outgoing, |el| {
                el.border_1().border_color(ob.border_hairline())
            })
    } else {
        bubble.bg(rgb(bubble_hex))
    };

    bubble = bubble
        .when(
            is_local_bot_card
                && !is_browser_takeover_card
                && !is_selected
                && highlight_alpha <= 0.01,
            |el| el.border_1().border_color(rgb(0x2A3140)),
        )
        .when(is_selected, |el| {
            el.border_1().border_color(rgb(palette.accent))
        })
        .when(highlight_alpha > 0.01, |el| {
            el.border_2()
                .border_color(TdesktopThemePalette::rgba_with_alpha(
                    palette.accent,
                    highlight_alpha,
                ))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if has_any_selection {
                    cx.stop_propagation();
                    act_dbl(this, BubbleUiAction::ToggleSelect(msg_id), cx);
                } else if ev.click_count == 2 {
                    cx.stop_propagation();
                    act_dbl(
                        this,
                        BubbleUiAction::ToggleReaction(msg_id, "❤️".to_string()),
                        cx,
                    );
                } else if ev.click_count == 1 {
                    cx.stop_propagation();
                    act_dbl(
                        this,
                        BubbleUiAction::StartBubbleTextSelection(
                            msg_id,
                            ev.position,
                            ev.modifiers.shift,
                        ),
                        cx,
                    );
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                act_rclick(
                    this,
                    BubbleUiAction::OpenContextMenu(msg_id, ev.position),
                    cx,
                );
            }),
        )
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            act_hover(this, BubbleUiAction::SetBubbleHover(msg_id, *hovered), cx);
        }));

    if !is_apple && group.show_sender_name && !is_outgoing {
        let name_hex = palette.peer_name_color(msg.sender_id as i64);
        bubble = bubble.child(
            div()
                .mb(px(2.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(name_hex))
                .child(msg.sender_name.clone()),
        );
    }

    if let Some(fwd) = meta.and_then(|m| m.forward_from.as_ref()) {
        let fwd_label = if lang_id.starts_with("zh") {
            format!("转发自 {}", fwd.sender_name)
        } else {
            format!("Forwarded from {}", fwd.sender_name)
        };
        let fwd_color = if is_apple_out {
            palette.msg_out_secondary_fg
        } else if is_apple {
            palette.text_secondary
        } else {
            palette.accent
        };
        let fwd_weight = if is_apple {
            FontWeight::MEDIUM
        } else {
            FontWeight::SEMIBOLD
        };
        bubble = bubble.child(
            div()
                .mb(px(palette.scaled_px(3.0)))
                .flex()
                .items_center()
                .gap(px(palette.scaled_px(4.0)))
                .child(tg_icon(
                    IconName::Forward,
                    palette.scaled_px(12.0),
                    fwd_color,
                ))
                .child(
                    div()
                        .text_size(px(palette.scaled_px(11.5)))
                        .font_weight(fwd_weight)
                        .text_color(rgb(fwd_color))
                        .child(fwd_label),
                ),
        );
    }

    if let Some(m) = meta {
        if m.via_bot_id.is_some() || m.via_bot_username.is_some() {
            let bot_handle = m
                .via_bot_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|u| {
                    if u.starts_with('@') {
                        u.to_string()
                    } else {
                        format!("@{u}")
                    }
                })
                .unwrap_or_else(|| format!("@bot{}", m.via_bot_id.unwrap_or(0)));
            let bot_id = m.via_bot_id;
            let handle_for_click = bot_handle.clone();
            let act_via = on_action.clone();
            let via_color = if is_apple_out {
                palette.msg_out_secondary_fg
            } else {
                palette.accent
            };
            bubble = bubble.child(
                div()
                    .id(SharedString::from(format!("via-bot-{msg_id}")))
                    .mb(px(2.0))
                    .text_size(px(palette.scaled_px(11.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(via_color))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act_via(
                            this,
                            BubbleUiAction::ClickViaBot(bot_id, handle_for_click.clone()),
                            cx,
                        );
                    }))
                    .child(format!("via {bot_handle}")),
            );
        }
    }

    if let Some(reply) = &msg.reply_to {
        let target_id = reply.message_id;
        let act_reply = on_action.clone();
        let reply_bg = if is_apple {
            ob.hover()
        } else {
            TdesktopThemePalette::rgba_with_alpha(palette.reply_bar_bg, 0.30)
        };
        let reply_bar = if is_apple {
            if is_dark { 0x6A6A6A } else { 0x8E8E93 }
        } else {
            palette.reply_bar_fg
        };
        let reply_sender_fg = if is_apple {
            palette.text_primary
        } else {
            palette.reply_bar_fg
        };
        let reply_snippet_fg = if is_apple {
            palette.text_secondary
        } else {
            palette.text_secondary
        };
        bubble = bubble.child(
            div()
                .id(SharedString::from(format!("reply-hdr-{}", msg_id)))
                .w_full()
                .min_w(px(0.0))
                .when(is_apple, |el| {
                    el.max_h(px(OPENBOT_REPLY_QUOTE_MAX_HEIGHT_PX))
                })
                .overflow_hidden()
                .mb(px(5.0))
                .pl(px(8.0))
                .pr(px(8.0))
                .py(px(4.0))
                .rounded(px(if is_apple { 8.0 } else { 6.0 }))
                .bg(reply_bg)
                .border_l_2()
                .border_color(rgb(reply_bar))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_reply(this, BubbleUiAction::ClickReplyQuote(target_id), cx);
                }))
                .child(
                    div()
                        .text_size(px(if is_apple { 13.0 } else { 11.5 }))
                        .font_weight(if is_apple {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::BOLD
                        })
                        .text_color(rgb(reply_sender_fg))
                        .truncate()
                        .child(reply.sender_name.clone()),
                )
                .child(
                    div()
                        .text_size(px(if is_apple { 13.0 } else { 11.5 }))
                        .text_color(rgb(reply_snippet_fg))
                        .truncate()
                        .child(reply.snippet.clone()),
                ),
        );
    }

    bubble = bubble.child(body_el);
    if !is_apple {
        bubble = bubble.child(render_bottom_meta_strip(
            msg,
            meta,
            is_outgoing,
            palette,
            lang_id,
        ));
    }
    if let Some(m) = meta {
        if m.discussion_chat_id.is_some() || m.comments_count.is_some() {
            let count = m.comments_count.unwrap_or(0);
            let is_zh = lang_id.starts_with("zh");
            let label = if count == 0 {
                if is_zh {
                    "发表评论".to_string()
                } else {
                    "Leave a comment".to_string()
                }
            } else if is_zh {
                format!("{count} 条评论")
            } else if count == 1 {
                "1 Comment".to_string()
            } else {
                format!("{count} Comments")
            };
            let act_comments = on_action.clone();
            let accent = rgb(palette.accent);
            let div_col = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.45);
            let hover_bg = TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.08);
            bubble = bubble.child(
                div()
                    .id(SharedString::from(format!(
                        "bubble-comments-footer-{msg_id}"
                    )))
                    .mt(px(6.0))
                    .pt(px(6.0))
                    .w_full()
                    .border_t_1()
                    .border_color(div_col)
                    .px(px(4.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_comments(this, BubbleUiAction::OpenPostComments(msg_id), cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(crate::theme::tg_icon_rgba(
                                IconName::FolderChat,
                                12.0,
                                accent,
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(accent)
                                    .child(label),
                            ),
                    )
                    .child(crate::theme::tg_icon_rgba(
                        IconName::ChevronRight,
                        11.0,
                        accent,
                    )),
            );
        }
    }

    if has_any_selection {
        let act_shield = on_action.clone();
        bubble = bubble.child(
            div()
                .id(SharedString::from(format!(
                    "bubble-select-shield-{}",
                    msg_id
                )))
                .absolute()
                .inset_0()
                .size_full()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_shield(this, BubbleUiAction::ToggleSelect(msg_id), cx);
                    }),
                ),
        );
    }

    if !msg.reactions.is_empty() {
        // Sort reaction pills per upstream `history_view_reactions.cpp:L177-L232`
        let raw_pills: Vec<ReactionPill> = msg
            .reactions
            .iter()
            .enumerate()
            .map(|(catalog_index, rx)| {
                let key = if rx.emoji == "⭐" {
                    ReactionKey::Paid
                } else {
                    ReactionKey::Emoji(rx.emoji.clone())
                };
                let mut pill = ReactionPill::new(key, rx.count as i32);
                pill.chosen = rx.user_reacted;
                pill.catalog_index = catalog_index;
                pill
            })
            .collect();
        let sorted_pills = sort_reaction_pills(raw_pills);

        if is_apple {
            let mut tapbacks = div()
                .absolute()
                .top(px(-12.0))
                .when(is_outgoing, |el| el.left(px(-10.0)))
                .when(!is_outgoing, |el| el.right(px(-10.0)))
                .flex()
                .items_center()
                .gap(px(3.0));
            for pill in sorted_pills {
                let em = pill.id.display_label();
                let act_rx = on_action.clone();
                let is_chosen = pill.chosen;
                let is_paid = pill.paid;
                let bg_hex = if is_paid {
                    0xFF9F0A
                } else if is_chosen {
                    if is_dark { 0x333336 } else { 0x1C1C1E }
                } else if is_dark {
                    0x242424
                } else {
                    0xEFEFF2
                };
                let count_fg = if is_chosen || is_paid {
                    0xFFFFFF
                } else {
                    palette.text_primary
                };
                let show_count = pill.count > 1;
                tapbacks = tapbacks.child(
                    div()
                        .id(SharedString::from(format!("rx-pill-{}-{}", msg_id, em)))
                        .h(px(26.0))
                        .min_w(px(26.0))
                        .px(px(if show_count { 7.0 } else { 5.0 }))
                        .rounded_full()
                        .bg(rgb(bg_hex))
                        .border_2()
                        .border_color(rgb(palette.stage_bg))
                        .shadow(palette.popover_shadows())
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(3.0))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener({
                                let em_l = em.clone();
                                let act_l = act_rx.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_l(
                                        this,
                                        BubbleUiAction::ToggleReaction(msg_id, em_l.clone()),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_rx(
                                    this,
                                    BubbleUiAction::OpenReactionVoters(msg_id, Some(em.clone())),
                                    cx,
                                );
                            }),
                        )
                        .text_size(px(14.0))
                        .child(pill.id.display_label())
                        .when(show_count, |el| {
                            el.child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(count_fg))
                                    .child(format!("{}", pill.count)),
                            )
                        }),
                );
            }
            bubble = bubble.child(tapbacks);
        } else {
            let mut rx_bar = div().flex().flex_wrap().gap(px(4.0)).mt(px(5.0));
            for pill in sorted_pills {
                let em = pill.id.display_label();
                let act_rx = on_action.clone();
                let is_chosen = pill.chosen;
                let is_paid = pill.paid;
                let bg_color: Rgba = if is_paid {
                    rgba(0xFFA5002E).into()
                } else if is_chosen {
                    rgb(palette.reaction_active_bg).into()
                } else {
                    rgb(palette.reaction_bg).into()
                };
                let fg_hex = if is_chosen && !is_paid {
                    0xFFFFFF
                } else if is_paid {
                    0xD97706
                } else {
                    palette.text_primary
                };
                rx_bar = rx_bar.child(
                    div()
                        .id(SharedString::from(format!("rx-pill-{}-{}", msg_id, em)))
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded_full()
                        .bg(bg_color)
                        .when(is_chosen, |el| {
                            el.border_1().border_color(rgb(palette.accent))
                        })
                        .when(is_paid && !is_chosen, |el| {
                            el.border_1().border_color(rgb(0xFFA500))
                        })
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener({
                                let em_l = em.clone();
                                let act_l = act_rx.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_l(
                                        this,
                                        BubbleUiAction::ToggleReaction(msg_id, em_l.clone()),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_rx(
                                    this,
                                    BubbleUiAction::OpenReactionVoters(msg_id, Some(em.clone())),
                                    cx,
                                );
                            }),
                        )
                        .text_size(px(12.0))
                        .child(pill.id.display_label())
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(fg_hex))
                                .child(format!("{}", pill.count)),
                        ),
                );
            }
            bubble = bubble.child(rx_bar);
        }
    }

    if group.show_tail && !is_apple {
        let tail_el = if is_outgoing {
            div()
                .absolute()
                .bottom(px(0.0))
                .right(px(-6.0))
                .child(tg_icon(IconName::BubbleTailOut, 12.0, bubble_hex))
        } else {
            div()
                .absolute()
                .bottom(px(0.0))
                .left(px(-6.0))
                .child(tg_icon(IconName::BubbleTailIn, 12.0, bubble_hex))
        };
        bubble = bubble.child(tail_el);
    }

    if bubble_widths_probe.is_some() || bubble_bounds_probe.is_some() {
        bubble = bubble.child(
            canvas(
                move |bounds, _window, _cx| {
                    let w = f32::from(bounds.size.width);
                    if w > 1.0 {
                        if let Some(ref probe) = bubble_widths_probe {
                            probe.borrow_mut().insert(msg_id, w);
                        }
                        if let Some(ref bounds_probe) = bubble_bounds_probe {
                            bounds_probe.borrow_mut().insert(msg_id, bounds);
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        );
    }

    // Full-height invisible outer side corridor (`[W, W+38] × [0, H]` incoming / `[-38, 0] × [0, H]`
    // outgoing, strictly within `stack`'s `56px` side margin and `[0, H]` row height) so diagonal
    // cursor movement from the upper/middle part of multi-line messages toward `CornerButton` never
    // drops hover (`history_view_reactions_button.cpp`).
    // Skipped in Apple/OpenBot mode where actions sit directly beside the bubble in `#message-shell`.
    if !has_any_selection && !is_apple {
        let act_gutter = on_action.clone();
        bubble = bubble.child(
            div()
                .id(SharedString::from(format!("bubble-gutter-{}", msg_id)))
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(38.0))
                .when(is_outgoing, |el| el.left(px(-38.0)))
                .when(!is_outgoing, |el| el.right(px(-38.0)))
                .on_hover(cx.listener(move |this, hovered, _, cx| {
                    act_gutter(
                        this,
                        BubbleUiAction::SetBubbleGutterHover(msg_id, *hovered),
                        cx,
                    );
                })),
        );
    }

    let show_hover_rx_overlay = reaction_overlay_mode.filter(|m| {
        !has_any_selection
            && !msg.is_local_only()
            && (!is_apple || !matches!(m, ReactionOverlayMode::CornerButton))
    });
    if let Some(overlay_mode) = show_hover_rx_overlay {
        let chosen_emojis: Vec<String> = msg
            .reactions
            .iter()
            .filter(|r| r.user_reacted)
            .map(|r| r.emoji.clone())
            .collect();
        let a_zone = on_action.clone();
        let a_bridge = on_action.clone();
        let a_exp = on_action.clone();
        let a_react = on_action.clone();
        bubble = bubble.child(render_hover_reaction_overlay(
            msg_id,
            is_outgoing,
            reaction_overlay_layout,
            overlay_mode,
            &chosen_emojis,
            palette,
            lang_id,
            cx,
            move |this, hovered, cx| {
                a_zone(
                    this,
                    BubbleUiAction::SetReactionBarHover(msg_id, hovered),
                    cx,
                );
            },
            move |this, hovered, cx| {
                a_bridge(
                    this,
                    BubbleUiAction::SetReactionBridgeHover(msg_id, hovered),
                    cx,
                );
            },
            move |this, cx| {
                a_exp(this, BubbleUiAction::ToggleReactionPicker(msg_id), cx);
            },
            move |this, emoji, cx| {
                a_react(this, BubbleUiAction::ToggleReaction(msg_id, emoji), cx);
            },
        ));
    }

    let bubble_element: AnyElement = bubble.into_any_element();

    let act_stack_hover = on_action.clone();
    let mut stack = div()
        .id(SharedString::from(format!("bubble-stack-{}", msg_id)))
        .flex()
        .flex_col()
        .flex_shrink_0()
        .when(!is_apple, |el| {
            el.when_some(definite_w, |b, bw| b.w(px(bw)).min_w(px(bw)).max_w(px(bw)))
                .when(definite_w.is_none(), |b| {
                    b.min_w(px(0.0)).max_w(px(eff_max_w))
                })
        })
        .when(is_apple, |el| el.min_w(px(0.0)).max_w(px(avail_w)))
        .when(is_outgoing, |el| {
            el.items_end().when(!is_apple, |e| e.ml(px(56.0)))
        })
        .when(!is_outgoing, |el| {
            el.items_start().when(!is_apple, |e| e.mr(px(56.0)))
        })
        .when(!has_any_selection, |el| {
            el.on_hover(cx.listener(move |this, hovered, _, cx| {
                act_stack_hover(
                    this,
                    BubbleUiAction::SetActionRowHover(msg_id, *hovered),
                    cx,
                );
            }))
        });

    if is_apple
        && !is_outgoing
        && !group.attached_to_prev
        && (extra.is_group_chat || (group.show_sender_name && !msg.sender_name.trim().is_empty()))
    {
        let sender_uid = msg.sender_id;
        let sender_name = crate::views::openbot::channel_view::resolve_channel_author_label(Some(
            &msg.sender_name,
        ))
        .to_string();
        let hue_name = extra
            .sender_hue_name
            .filter(|h| TdesktopThemePalette::is_tinted_bot_hue(h))
            .unwrap_or_else(|| TdesktopThemePalette::bot_hue_name_for_id(sender_uid));
        let (_, _, author_fg_hex) = TdesktopThemePalette::bot_hue_colors(hue_name, is_dark);
        let act_dm = on_action.clone();
        let click_name = sender_name.clone();
        stack = stack.child(
            div()
                .id(SharedString::from(format!(
                    "openbot-group-author-{}",
                    msg_id
                )))
                .pl(px(4.0))
                .mb(px(if !msg.reactions.is_empty() { 10.0 } else { 3.0 }))
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "openbot-author-link-{}",
                            msg_id
                        )))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(author_fg_hex))
                        .when(sender_uid > 0, |el| {
                            el.cursor_pointer().hover(|s| s.underline()).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_dm(
                                        this,
                                        BubbleUiAction::OpenSenderDm {
                                            user_id: sender_uid,
                                            sender_name: click_name.clone(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child(sender_name),
                ),
        );
    }

    if is_apple {
        let show_beside_actions =
            !has_any_selection && (is_row_hovered || show_hover_rx_overlay.is_some());
        let beside_actions_el: Option<AnyElement> = if show_beside_actions {
            let a_more = on_action.clone();
            let hover_bg = ob.hover();
            let icon_c = ob.text_muted();
            let make_btn =
                |id_suffix: &str, icon: OpenBotStageIcon, icon_px: f32, act: BubbleUiAction| {
                    let cb = on_action.clone();
                    div()
                        .id(SharedString::from(format!(
                            "msg-act-{}-{}",
                            id_suffix, msg_id
                        )))
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                cb(this, act.clone(), cx);
                            }),
                        )
                        .child(openbot_stage_icon(icon, icon_px, icon_c))
                };
            let mut action_row = div()
                .id(SharedString::from(format!("message-action-row-{}", msg_id)))
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(px(2.0));

            if !msg.is_local_only() {
                action_row = action_row
                    .child(make_btn(
                        "react",
                        OpenBotStageIcon::Smile,
                        15.0,
                        BubbleUiAction::ToggleReactionPicker(msg_id),
                    ))
                    .child(make_btn(
                        "reply",
                        OpenBotStageIcon::Reply,
                        15.0,
                        BubbleUiAction::Context(ContextMenuAction::Reply(msg_id)),
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("msg-act-more-{}", msg_id)))
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    a_more(
                                        this,
                                        BubbleUiAction::OpenContextMenu(msg_id, ev.position),
                                        cx,
                                    );
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::MoreHorizontal,
                                15.0,
                                icon_c,
                            )),
                    );
            } else {
                action_row = action_row
                    .child(make_btn(
                        "copy",
                        OpenBotStageIcon::Copy,
                        14.0,
                        BubbleUiAction::CopyMessageText(msg_id),
                    ))
                    .child(make_btn(
                        "reply",
                        OpenBotStageIcon::Reply,
                        15.0,
                        BubbleUiAction::Context(ContextMenuAction::Reply(msg_id)),
                    ));
            }

            let hover_time = format_message_hover_time_info(
                msg,
                meta,
                is_outgoing,
                chrono::Local::now(),
                lang_id,
            );
            let delivery_icon_el: Option<AnyElement> = (is_outgoing && !msg.is_local_only())
                .then(|| {
                    let (icon, tint) = match msg.delivery_status {
                        DeliveryStatus::Sending => (IconName::ClockSending, palette.text_secondary),
                        DeliveryStatus::Sent => (IconName::CheckSingle, palette.text_secondary),
                        DeliveryStatus::Read => (IconName::CheckDouble, palette.accent),
                        DeliveryStatus::Failed => (IconName::Close, 0xFF453A),
                    };
                    tg_icon(icon, 11.0, tint).into_any_element()
                });
            let hover_time_el: Option<AnyElement> = (!hover_time.is_empty()).then(|| {
                let secondary_color = if hover_time.is_failed {
                    ob.danger()
                } else {
                    ob.text_dim()
                };
                let split_secondary = hover_time
                    .secondary_meta
                    .as_deref()
                    .is_some_and(|s| s.contains(" · "))
                    && !hover_time.primary_time.is_empty();
                let inline_secondary = if split_secondary {
                    None
                } else {
                    hover_time.secondary_meta.clone()
                };
                let stacked_secondary = if split_secondary {
                    hover_time.secondary_meta.clone()
                } else {
                    None
                };
                div()
                    .id(SharedString::from(format!("message-hover-time-{}", msg_id)))
                    .flex()
                    .flex_col()
                    .when(!is_outgoing, |el| el.items_start())
                    .when(is_outgoing, |el| el.items_end())
                    .px(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.5))
                            .whitespace_nowrap()
                            .when_some(delivery_icon_el, |row, ic| row.child(ic))
                            .when(!hover_time.primary_time.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_size(px(11.0))
                                        .line_height(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .child(hover_time.primary_time.clone()),
                                )
                            })
                            .when_some(inline_secondary, |row, sec| {
                                let txt = if hover_time.primary_time.is_empty() {
                                    sec
                                } else {
                                    format!("· {sec}")
                                };
                                row.child(
                                    div()
                                        .text_size(px(10.5))
                                        .line_height(px(13.0))
                                        .text_color(secondary_color)
                                        .child(txt),
                                )
                            }),
                    )
                    .when_some(stacked_secondary, |col, sec| {
                        col.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(10.0))
                                .line_height(px(12.0))
                                .text_color(secondary_color)
                                .child(sec),
                        )
                    })
                    .into_any_element()
            });

            let hover_dock = div()
                .id(SharedString::from(format!("message-hover-dock-{}", msg_id)))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .pb(px(2.0))
                .gap(px(1.0))
                .when(!is_outgoing, |el| el.items_start().pl(px(8.0)))
                .when(is_outgoing, |el| el.items_end().pr(px(8.0)))
                .child(action_row)
                .when_some(hover_time_el, |col, time_row| col.child(time_row));
            Some(hover_dock.into_any_element())
        } else {
            None
        };

        let mut message_shell = div()
            .id(SharedString::from(format!("message-shell-{}", msg_id)))
            .flex()
            .flex_row()
            .items_end()
            .when(is_outgoing, |el| el.justify_end())
            .when(!is_outgoing, |el| el.justify_start());
        if is_outgoing {
            if let Some(actions) = beside_actions_el {
                message_shell = message_shell.child(actions);
            }
            message_shell = message_shell.child(bubble_element);
        } else {
            message_shell = message_shell.child(bubble_element);
            if let Some(actions) = beside_actions_el {
                message_shell = message_shell.child(actions);
            }
        }
        stack = stack.child(message_shell);
    } else {
        stack = stack.child(bubble_element);
    }

    if let Some(kb) = &msg.bot_keyboard {
        let a_bot = on_action.clone();
        stack = stack.child(render_inline_bot_keyboard(
            msg_id,
            kb,
            extra.pending_callback_buttons,
            palette,
            cx,
            move |this, i, cx| {
                a_bot(this, BubbleUiAction::Interactive(i), cx);
            },
        ));
    }

    if is_apple && !has_any_selection && bubble_layout.pending_error_retry {
        let a_retry = on_action.clone();
        stack = stack.child(
            div()
                .id(SharedString::from(format!("bubble-retry-row-{}", msg_id)))
                .mt(px(4.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(ob.danger())
                        .child(tr_str(lang_id, "发送失败", "Failed to send")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("bubble-retry-btn-{}", msg_id)))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.danger())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.danger())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_retry(this, BubbleUiAction::RetryFailedMessage(msg_id), cx);
                            }),
                        )
                        .child(tr_str(lang_id, "重试", "Retry")),
                ),
        );
    }

    if is_apple && !has_any_selection {
        let has_steps = !is_outgoing && (!extra.turn_steps.is_empty() || extra.has_turn_trace);
        if has_steps {
            let a_steps = on_action.clone();
            let hover_bg = ob.hover();
            let is_zh = lang_id.starts_with("zh");
            let sum_step_ms: u64 = extra.turn_steps.iter().filter_map(|s| s.duration_ms).sum();
            let display_duration_ms = extra
                .turn_duration_ms
                .or_else(|| (sum_step_ms > 0).then_some(sum_step_ms));
            let count = extra.turn_steps.len();
            let failed_count = extra.turn_steps.iter().filter(|s| s.failed).count();
            let opens_trace = extra.has_turn_trace;
            let steps_lbl = if count > 0 {
                if is_zh {
                    format!("{count} 个步骤")
                } else if count == 1 {
                    "1 step".to_string()
                } else {
                    format!("{count} steps")
                }
            } else if is_zh {
                "执行追踪".to_string()
            } else {
                "Trace".to_string()
            };
            let fail_lbl = if failed_count > 0 {
                Some(if is_zh {
                    format!("{failed_count} 个失败")
                } else {
                    format!("{failed_count} failed")
                })
            } else {
                None
            };
            let dur_lbl = display_duration_ms.map(|ms| format_turn_duration(ms, is_zh));
            let a_inline = on_action.clone();
            stack = stack.child(
                div()
                    .id(SharedString::from(format!("msg-steps-row-{}", msg_id)))
                    .pt(px(3.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("msg-steps-toggle-{}", msg_id)))
                            .h(px(24.0))
                            .px(px(7.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if opens_trace {
                                        a_steps(this, BubbleUiAction::OpenTurnTrace(msg_id), cx);
                                    } else {
                                        a_steps(this, BubbleUiAction::ToggleAgentSteps(msg_id), cx);
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(ob.text_muted())
                                    .child(steps_lbl),
                            )
                            .when_some(fail_lbl, |row, lbl| {
                                row.child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.danger())
                                        .child(lbl),
                                )
                            })
                            .when_some(dur_lbl, |row, lbl| {
                                row.child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_muted())
                                        .child(lbl),
                                )
                            })
                            .child(openbot_stage_icon(
                                if !opens_trace && extra.steps_expanded {
                                    OpenBotStageIcon::ChevronDown
                                } else {
                                    OpenBotStageIcon::ChevronRight
                                },
                                12.0,
                                ob.text_muted(),
                            )),
                    )
                    .when(opens_trace && !extra.turn_steps.is_empty(), |row| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("msg-steps-inline-{}", msg_id)))
                                .h(px(22.0))
                                .px(px(5.0))
                                .rounded(px(5.0))
                                .hover(move |s| s.bg(hover_bg))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_inline(
                                            this,
                                            BubbleUiAction::ToggleAgentSteps(msg_id),
                                            cx,
                                        );
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    if extra.steps_expanded {
                                        OpenBotStageIcon::ChevronDown
                                    } else {
                                        OpenBotStageIcon::ListTasks
                                    },
                                    11.5,
                                    ob.text_dim(),
                                )),
                        )
                    }),
            );

            if extra.steps_expanded && !extra.turn_steps.is_empty() {
                stack = stack.child(render_openbot_agent_step_list(
                    msg_id,
                    extra.turn_steps,
                    palette,
                    lang_id,
                ));
            }
        }
    }
    let _ = is_last_outgoing;

    let base_pt: f32 = if group.attached_to_prev {
        if is_apple {
            bubble_layout.grouped_gap_px
        } else {
            2.0
        }
    } else if is_apple {
        bubble_layout.entry_gap_px
    } else {
        7.0
    };
    let row_pt: f32 = if is_apple && !msg.reactions.is_empty() && !group.show_sender_name {
        base_pt.max(16.0)
    } else {
        base_pt
    };

    let mut row = div()
        .id(SharedString::from(format!("msg-row-{}", msg_id)))
        .relative()
        .w_full()
        .px(px(16.0))
        .pt(px(row_pt))
        .flex_shrink_0()
        .flex()
        .items_end()
        .when(has_any_selection, |el| {
            el.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_sel(this, BubbleUiAction::ToggleSelect(msg_id), cx);
                }),
            )
        })
        .when(highlight_alpha > 0.01, |el| {
            el.bg(TdesktopThemePalette::rgba_with_alpha(
                palette.accent,
                highlight_alpha * 0.14,
            ))
        });

    if has_any_selection {
        row = row.child(
            div()
                .w(px(22.0))
                .h(px(22.0))
                .mr(px(10.0))
                .mb(px(8.0))
                .rounded_full()
                .border_2()
                .border_color(rgb(if is_selected {
                    palette.accent
                } else {
                    palette.text_secondary
                }))
                .when(is_selected, |el| {
                    el.bg(rgb(palette.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(IconName::SelectCheck, 12.0, 0xFFFFFF))
                }),
        );
    }

    if !is_outgoing && group.reserve_avatar_column {
        let av_src = meta
            .and_then(|m| m.avatar_url.as_deref())
            .and_then(|u| resolve_image_source(u, None));
        let av_size = if is_apple {
            APPLE_AVATAR_SIZE
        } else {
            MSG_PHOTO_SIZE
        };
        let av_skip = if is_apple {
            APPLE_AVATAR_SKIP
        } else {
            MSG_PHOTO_SKIP
        };
        let sender_uid = msg.sender_id;
        let sender_name = msg.sender_name.clone();
        let act_av_dm = on_action.clone();
        row = row.child(
            div()
                .w(px(av_skip))
                .pr(px(if is_apple { 4.0 } else { 6.0 }))
                .flex_shrink_0()
                .flex()
                .justify_start()
                .when(group.show_bottom_avatar, |el| {
                    let sender_hover_key = format!("bubble-sender-avatar:{msg_id}");
                    let av_inner: AnyElement = if let Some(src) = av_src {
                        div()
                            .w(px(av_size))
                            .h(px(av_size))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(rgb(palette.peer_avatar_color(msg.sender_id as i64)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(img(src).size_full().object_fit(ObjectFit::Cover))
                            .into_any_element()
                    } else if let Some(fab) = active_fabushi_bot
                        .filter(|f| !extra.is_group_chat && !f.avatar_shape.eq_ignore_ascii_case("classic"))
                    {
                        if is_apple {
                            super::openbot_stage_chrome::render_fabushi_plush_avatar_interactive(
                                format!("bubble-sender:{msg_id}"),
                                Some(&sender_hover_key),
                                Some(fab),
                                &fab.agent_id,
                                av_size,
                                fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
                                None,
                                false,
                                crate::components::bloub_avatar::AvatarMotionMode::Hover,
                                false,
                                palette.mode.is_dark(),
                            )
                            .into_any_element()
                        } else {
                            render_grok_persona_avatar(
                                &fab.agent_id,
                                &fab.avatar_shape,
                                &fab.avatar_color,
                                &msg.avatar_initials,
                                av_size,
                                GrokPersonaState::from_activity_str(&fab.execution_state, false),
                                palette.stage_bg,
                                false,
                            )
                            .into_any_element()
                        }
                    } else if is_apple
                        && (extra.sender_avatar_spec.is_some()
                            || extra.sender_is_bot
                            || extra.sender_hue_name.is_some())
                    {
                        let (seed_owned, raw_shape, raw_color) =
                            if let Some((s, sh, c)) = extra.sender_avatar_spec {
                                let seed = if s.trim().is_empty() {
                                    format!("bot-{}", msg.sender_id)
                                } else {
                                    s.to_string()
                                };
                                (seed, sh, if c.trim().is_empty() { extra.sender_hue_name.unwrap_or("") } else { c })
                            } else {
                                (
                                    format!("bot-{}", msg.sender_id),
                                    "",
                                    extra.sender_hue_name.unwrap_or(""),
                                )
                            };
                        crate::components::avatar::render_resolved_fabushi_bot_avatar_interactive(
                            format!("bubble-sender:{msg_id}"),
                            Some(&sender_hover_key),
                            &seed_owned,
                            raw_shape,
                            raw_color,
                            av_size,
                            fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
                            None,
                            false,
                            crate::components::bloub_avatar::AvatarMotionMode::Hover,
                            false,
                            None,
                            palette.mode.is_dark(),
                        )
                        .into_any_element()
                    } else if is_apple {
                        crate::components::avatar::render_canonical_user_avatar_interactive(
                            format!("bubble-sender:{msg_id}"),
                            Some(&sender_hover_key),
                            sender_uid,
                            &msg.sender_name,
                            None,
                            meta.and_then(|m| m.avatar_url.as_deref()),
                            av_size,
                            false,
                            palette.mode.is_dark(),
                        )
                        .into_any_element()
                    } else {
                        let resolved_photo = meta
                            .and_then(|m| m.avatar_url.as_deref())
                            .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None));
                        let has_photo = resolved_photo.is_some();
                        div()
                            .w(px(av_size))
                            .h(px(av_size))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(rgb(palette.peer_avatar_color(msg.sender_id as i64)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .when_some(resolved_photo, |a, src| {
                                a.child(img(src).w(px(av_size)).h(px(av_size)).object_fit(ObjectFit::Cover))
                            })
                            .when(!has_photo, |a| {
                                a.child(msg.avatar_initials.clone())
                            })
                            .into_any_element()
                    };

                    el.child(
                        div()
                            .id(SharedString::from(format!("group-sender-avatar-{}", msg_id)))
                            .on_hover(cx.listener(move |_this, hovered: &bool, _w, cx| {
                                if crate::components::bloub_avatar::set_live_avatar_group_hover(
                                    &sender_hover_key,
                                    *hovered,
                                ) {
                                    cx.notify();
                                }
                            }))
                            .when(is_apple && extra.is_group_chat && sender_uid > 0, |btn| {
                                let click_name = sender_name.clone();
                                btn.cursor_pointer().on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_av_dm(
                                            this,
                                            BubbleUiAction::OpenSenderDm {
                                                user_id: sender_uid,
                                                sender_name: click_name.clone(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                            })
                            .child(av_inner),
                    )
                }),
        );
    }

    let aligned_row = if is_outgoing {
        row.justify_end().child(stack)
    } else {
        row.justify_start().child(stack)
    };
    let wrapped_row = if is_apple && extra.is_direct_human {
        div()
            .w_full()
            .flex()
            .justify_center()
            .child(div().w_full().max_w(px(760.0)).child(aligned_row))
            .into_any_element()
    } else {
        aligned_row.into_any_element()
    };

    if date_divider_label.is_none() && !is_unread_anchor {
        return div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .child(wrapped_row)
            .when_some(row_heights_probe, |el, probe| {
                el.child(make_row_height_probe_canvas(msg_id, probe))
            })
            .into_any_element();
    }

    div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .flex_shrink_0()
        .when_some(date_divider_label, |col, label| {
            if is_apple {
                col.child(
                    div()
                        .w_full()
                        .pt(px(14.0))
                        .pb(px(6.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(label.to_string()),
                        ),
                )
            } else {
                col.child(
                    div()
                        .w_full()
                        .py(px(10.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(palette.service_pill_rgba())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.service_pill_fg))
                                .child(label.to_string()),
                        ),
                )
            }
        })
        .when(is_unread_anchor, |col| {
            col.child(
                div().w_full().py(px(8.0)).flex_shrink_0().child(
                    div()
                        .w_full()
                        .py(px(4.0))
                        .when(is_apple, |el| {
                            el.bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.08))
                        })
                        .when(!is_apple, |el| el.bg(palette.service_pill_rgba()))
                        .flex()
                        .justify_center()
                        .text_size(px(if is_apple { 13.0 } else { 11.5 }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(palette.accent))
                        .child(crate::i18n::tr_key_or(
                            lang_id,
                            "lng_unread_bar",
                            "Unread Messages",
                        )),
                ),
            )
        })
        .child(wrapped_row)
        .when_some(row_heights_probe, |el, probe| {
            el.child(make_row_height_probe_canvas(msg_id, probe))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_bubble_inner_content_ext<V: 'static>(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    is_outgoing: bool,
    long_expanded: bool,
    max_media_width: f32,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    bot_assist: Option<BotAssistRenderContext<'_>>,
    text_selection: Option<&RichTextSelectionContext>,
    pending_callback_buttons: Option<&HashSet<(u64, String)>>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let msg_id = msg.id;
    let explicit_entities = meta.map(|m| m.entities.as_slice()).unwrap_or(&[]);

    if let Some(doc) = meta.and_then(|m| m.document.as_ref()) {
        let a_dl = on_action.clone();
        let mut col = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(6.0))
            .child(render_document_card(
                msg_id,
                doc,
                is_outgoing,
                palette,
                cx,
                move |this, mid, u, n, cx| {
                    a_dl(this, BubbleUiAction::DownloadDoc(mid, u, n), cx);
                },
            ));
        if let MessageContent::Text { text, .. } = &msg.content {
            if !text.is_empty() && text != &doc.file_name {
                let a_rt = on_action.clone();
                col = col.child(render_rich_message_body_with_selection(
                    msg_id,
                    text,
                    explicit_entities,
                    revealed_spoilers,
                    expanded_quotes,
                    copied_code_msg,
                    palette,
                    lang_id,
                    is_outgoing,
                    text_selection,
                    cx,
                    move |this, r, cx| a_rt(this, BubbleUiAction::RichText(r), cx),
                ));
            }
        }
        return col.into_any_element();
    }

    if let Some(contact) = meta.and_then(|m| m.contact.as_ref()) {
        let a_c = on_action.clone();
        return render_contact_card(
            msg_id,
            contact,
            palette,
            lang_id,
            cx,
            move |this, uid, cx| {
                a_c(this, BubbleUiAction::OpenContact(uid), cx);
            },
        );
    }

    match &msg.content {
        MessageContent::Text { text, .. } => {
            let a_rt = on_action.clone();
            let preview = if palette.is_apple_style() {
                Some(compute_message_preview(text, false, long_expanded))
            } else {
                None
            };
            let display_text = preview
                .as_ref()
                .map(|p| p.preview_text.as_str())
                .unwrap_or(text.as_str());
            let show_more_avail = preview.as_ref().is_some_and(|p| p.show_more_available);
            let is_collapsed = preview.as_ref().is_some_and(|p| p.collapsed);
            let mut col = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w(px(0.0))
                .gap(px(4.0))
                .child(render_rich_message_body_with_selection(
                    msg_id,
                    display_text,
                    explicit_entities,
                    revealed_spoilers,
                    expanded_quotes,
                    copied_code_msg,
                    palette,
                    lang_id,
                    is_outgoing,
                    text_selection,
                    cx,
                    move |this, r, cx| a_rt(this, BubbleUiAction::RichText(r), cx),
                ));
            if show_more_avail {
                let ob = palette.openbot_palette();
                let a_long = on_action.clone();
                let hover_bg = ob.hover();
                col = col.child(
                    div()
                        .id(SharedString::from(format!("msg-long-toggle-{}", msg_id)))
                        .mt(px(4.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_long(this, BubbleUiAction::ToggleLongMessage(msg_id), cx);
                            }),
                        )
                        .child(if is_collapsed {
                            tr_str(lang_id, "显示全部", "Show full")
                        } else {
                            tr_str(lang_id, "收起长消息", "Show less")
                        }),
                );
            }
            if let Some(m) = meta {
                if m.show_translation {
                    if let Some(ref tr_txt) = m.translated_text {
                        let is_apple_out = palette.is_apple_style() && is_outgoing;
                        col = col.child(
                            div()
                                .mt(px(4.0))
                                .pt(px(5.0))
                                .border_t_1()
                                .border_color(if is_apple_out {
                                    TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.25)
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.45)
                                })
                                .text_size(px(12.5))
                                .text_color(rgb(if is_apple_out {
                                    palette.msg_out_secondary_fg
                                } else {
                                    palette.accent
                                }))
                                .child(render_selectable_plain_text(
                                    SharedString::from(format!("rich-tr-{}", msg_id)),
                                    format!("🌐 {}", tr_txt),
                                    "\n",
                                    text_selection,
                                )),
                        );
                    }
                }
                if let Some(ref wp) = m.webpage {
                    let a_url = on_action.clone();
                    let a_iv = on_action.clone();
                    let a_rc = on_action.clone();
                    let wp_url_rc = wp.url.clone();
                    col = col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    a_rc(
                                        this,
                                        BubbleUiAction::OpenLinkContextMenu(
                                            msg_id,
                                            wp_url_rc.clone(),
                                            ev.position,
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(render_webpage_preview_card(
                                msg_id,
                                wp,
                                palette,
                                lang_id,
                                cx,
                                move |this, u, cx| a_url(this, BubbleUiAction::OpenWebUrl(u), cx),
                                move |this, u, t, cx| {
                                    a_iv(this, BubbleUiAction::OpenInstantView(u, t), cx)
                                },
                            )),
                    );
                }
            }
            col.into_any_element()
        }
        MessageContent::Media {
            media_type,
            url,
            width,
            height,
            duration_secs,
            file_size_bytes,
            caption,
            is_streaming,
        } => {
            let local_path = meta.and_then(|m| m.local_media_path.as_deref());
            let is_spoiler = meta.map_or(false, |m| m.is_spoiler_media);
            let invert_caption = meta.map_or(false, |m| m.invert_caption);
            let a_m = on_action.clone();
            render_media_bubble_card(
                msg_id,
                *media_type,
                url,
                local_path,
                *width,
                *height,
                *duration_secs,
                *file_size_bytes,
                caption.as_deref(),
                *is_streaming,
                is_spoiler,
                invert_caption,
                max_media_width,
                revealed_spoilers,
                expanded_quotes,
                copied_code_msg,
                explicit_entities,
                palette,
                lang_id,
                is_outgoing,
                text_selection,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            )
        }
        MessageContent::Album { items, caption } => {
            let is_spoiler = meta.map_or(false, |m| m.is_spoiler_media);
            let invert_caption = meta.map_or(false, |m| m.invert_caption);
            let a_m = on_action.clone();
            render_album_mosaic_card(
                msg_id,
                items,
                caption.as_deref(),
                is_spoiler,
                invert_caption,
                max_media_width,
                revealed_spoilers,
                expanded_quotes,
                copied_code_msg,
                explicit_entities,
                palette,
                lang_id,
                is_outgoing,
                text_selection,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            )
        }
        MessageContent::Voice {
            duration_secs,
            waveform_5bit,
            playback_position_secs,
            is_playing,
            playback_speed,
            transcript,
            ..
        } => {
            let a_m = on_action.clone();
            render_voice_waveform_card(
                msg_id,
                *duration_secs,
                waveform_5bit,
                *playback_position_secs,
                *is_playing,
                *playback_speed,
                transcript.as_deref(),
                palette,
                is_outgoing,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            )
        }
        MessageContent::VideoNote {
            url,
            duration_secs,
            diameter,
            playback_position_secs,
            is_playing,
            is_muted,
            ..
        } => {
            let local_path = meta.and_then(|m| m.local_media_path.as_deref());
            let a_m = on_action.clone();
            render_video_note_card(
                msg_id,
                url,
                local_path,
                *duration_secs,
                *diameter,
                *playback_position_secs,
                *is_playing,
                *is_muted,
                palette,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            )
        }
        MessageContent::Poll {
            question,
            poll_type,
            options,
            total_votes,
            is_closed,
            selected_option_id,
        } => {
            let a_i = on_action.clone();
            render_poll_card(
                msg_id,
                question,
                *poll_type,
                options,
                *total_votes,
                *is_closed,
                *selected_option_id,
                meta,
                is_outgoing,
                palette,
                lang_id,
                cx,
                move |this, ia, cx| a_i(this, BubbleUiAction::Interactive(ia), cx),
            )
        }
        MessageContent::Location {
            latitude,
            longitude,
            title,
            address,
        } => render_location_card(*latitude, *longitude, title, address, palette),
        MessageContent::Call {
            call_type,
            direction,
            duration_secs,
            status_text,
        } => {
            let a_i = on_action.clone();
            render_call_card(
                msg_id,
                *call_type,
                *direction,
                *duration_secs,
                status_text,
                palette,
                cx,
                move |this, ia, cx| {
                    a_i(this, BubbleUiAction::Interactive(ia), cx);
                },
            )
        }
        MessageContent::Story {
            user_name,
            avatar_initials,
            caption,
            preview_color,
            expires_in,
        } => {
            let a_i = on_action.clone();
            render_story_card(
                msg_id,
                user_name,
                avatar_initials,
                caption,
                *preview_color,
                expires_in,
                palette,
                cx,
                move |this, ia, cx| {
                    a_i(this, BubbleUiAction::Interactive(ia), cx);
                },
            )
        }
        MessageContent::Invoice {
            title,
            description,
            amount_stars,
            currency,
            status,
            receipt_id,
        } => {
            let a_i = on_action.clone();
            render_invoice_card(
                msg_id,
                title,
                description,
                *amount_stars,
                currency,
                *status,
                receipt_id.as_deref(),
                palette,
                cx,
                move |this, ia, cx| a_i(this, BubbleUiAction::Interactive(ia), cx),
            )
        }
        MessageContent::BotKeyboard { rows } => {
            let a_i = on_action.clone();
            render_inline_bot_keyboard(
                msg_id,
                rows,
                pending_callback_buttons,
                palette,
                cx,
                move |this, ia, cx| {
                    a_i(this, BubbleUiAction::Interactive(ia), cx);
                },
            )
        }
        MessageContent::GenerativeCard(card) => {
            let a_i = on_action.clone();
            super::cards::render_generative_card(msg_id, card, palette, cx, move |this, ia, cx| {
                a_i(this, BubbleUiAction::Interactive(ia), cx);
            })
        }
        MessageContent::LocalBotAssistCard(card) => {
            let cid = card.card_id();
            let login_draft = bot_assist.as_ref().and_then(|ba| ba.login_drafts.get(cid));
            let click_draft = bot_assist.as_ref().and_then(|ba| ba.click_drafts.get(cid));
            let domain_prompt = bot_assist
                .as_ref()
                .and_then(|ba| ba.domain_prompts.get(cid));
            let active_field = bot_assist
                .as_ref()
                .and_then(|ba| ba.active_field)
                .and_then(|(active_cid, field)| (active_cid == cid).then_some(*field));
            let ime_preedit = bot_assist
                .as_ref()
                .filter(|_| active_field.is_some())
                .and_then(|ba| ba.ime_preedit);
            let agent_name = bot_assist.as_ref().and_then(|ba| ba.agent_name);
            let a_i = on_action.clone();
            render_bot_assist_card(
                card,
                login_draft,
                active_field,
                ime_preedit,
                click_draft,
                domain_prompt,
                agent_name,
                palette,
                lang_id,
                cx,
                move |this, ia, cx| a_i(this, BubbleUiAction::Interactive(ia), cx),
            )
        }
        MessageContent::AgentPlanCard(plan) => {
            render_agent_plan_card(msg_id, plan, palette, lang_id, cx, on_action)
        }
        MessageContent::ContextCompactionMarker(marker) => div()
            .text_size(px(12.0))
            .child(marker.summary_text(lang_id.starts_with("zh")))
            .into_any_element(),
        MessageContent::Service { text, .. } => div()
            .text_size(px(12.0))
            .child(text.clone())
            .into_any_element(),
        MessageContent::Document {
            file_id,
            file_name,
            mime_type,
            size_bytes,
            caption,
        } => {
            let doc_meta = DocumentMeta {
                file_name: file_name.clone(),
                mime_type: mime_type.clone(),
                file_size_bytes: *size_bytes,
                download_url: file_id.clone(),
                local_path: meta.and_then(|m| m.local_media_path.clone()).or_else(|| {
                    super::rich_meta::lookup_local_media_path(file_id)
                        .map(|p| p.display().to_string())
                }),
                is_downloading: meta
                    .and_then(|m| m.document.as_ref())
                    .is_some_and(|d| d.is_downloading),
                download_progress: meta
                    .and_then(|m| m.document.as_ref())
                    .map(|d| d.download_progress)
                    .unwrap_or(0.0),
            };
            let a_d = on_action.clone();
            let mut col = div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(render_document_card(
                    msg_id,
                    &doc_meta,
                    is_outgoing,
                    palette,
                    cx,
                    move |this, mid, u, n, cx| {
                        a_d(this, BubbleUiAction::DownloadDoc(mid, u, n), cx)
                    },
                ));
            if let Some(cap) = caption.as_deref().filter(|c| !c.trim().is_empty()) {
                let a_rt = on_action.clone();
                col = col.child(render_rich_message_body_with_selection(
                    msg_id,
                    cap,
                    explicit_entities,
                    revealed_spoilers,
                    expanded_quotes,
                    copied_code_msg,
                    palette,
                    lang_id,
                    is_outgoing,
                    text_selection,
                    cx,
                    move |this, r, cx| a_rt(this, BubbleUiAction::RichText(r), cx),
                ));
            }
            col.into_any_element()
        }
        MessageContent::Audio {
            duration_secs,
            title,
            performer,
            size_bytes,
            playback_position_secs,
            is_playing,
            playback_speed,
            caption,
            ..
        } => {
            let a_m = on_action.clone();
            let card = render_audio_card(
                msg_id,
                *duration_secs,
                title.as_deref(),
                performer.as_deref(),
                *size_bytes,
                *playback_position_secs,
                *is_playing,
                *playback_speed,
                palette,
                is_outgoing,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            );
            if let Some(cap) = caption.as_deref().filter(|c| !c.trim().is_empty()) {
                let a_rt = on_action.clone();
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(card)
                    .child(render_rich_message_body_with_selection(
                        msg_id,
                        cap,
                        explicit_entities,
                        revealed_spoilers,
                        expanded_quotes,
                        copied_code_msg,
                        palette,
                        lang_id,
                        is_outgoing,
                        text_selection,
                        cx,
                        move |this, r, cx| a_rt(this, BubbleUiAction::RichText(r), cx),
                    ))
                    .into_any_element()
            } else {
                card
            }
        }
        MessageContent::Sticker {
            file_id,
            emoji,
            width,
            height,
            is_animated,
            is_video,
        } => {
            let local_path = meta.and_then(|m| m.local_media_path.as_deref());
            render_sticker_card(
                msg_id,
                file_id,
                local_path,
                emoji,
                *width,
                *height,
                *is_animated,
                *is_video,
                palette,
            )
        }
        MessageContent::Animation {
            file_id,
            width,
            height,
            duration_secs,
            caption,
            ..
        } => {
            let local_path = meta.and_then(|m| m.local_media_path.as_deref());
            let is_spoiler = meta.map_or(false, |m| m.is_spoiler_media);
            let invert_caption = meta.map_or(false, |m| m.invert_caption);
            let a_m = on_action.clone();
            render_animation_card(
                msg_id,
                file_id,
                local_path,
                *width,
                *height,
                *duration_secs,
                caption.as_deref(),
                is_spoiler,
                invert_caption,
                max_media_width,
                revealed_spoilers,
                expanded_quotes,
                copied_code_msg,
                explicit_entities,
                palette,
                lang_id,
                is_outgoing,
                text_selection,
                cx,
                move |this, ma, cx| a_m(this, BubbleUiAction::Media(ma), cx),
            )
        }
        MessageContent::Contact {
            phone_number,
            first_name,
            last_name,
            user_id,
        } => {
            let contact_meta = ContactMeta {
                first_name: first_name.clone(),
                last_name: last_name.clone().unwrap_or_default(),
                phone_number: phone_number.clone(),
                user_id: *user_id,
            };
            let a_c = on_action.clone();
            render_contact_card(
                msg_id,
                &contact_meta,
                palette,
                lang_id,
                cx,
                move |this, uid, cx| {
                    a_c(this, BubbleUiAction::OpenContact(uid), cx);
                },
            )
        }
        MessageContent::LiveLocation {
            latitude,
            longitude,
            heading,
            live_period_seconds,
            expires_at_ms,
        } => render_live_location_card(
            *latitude,
            *longitude,
            *heading,
            *live_period_seconds,
            *expires_at_ms,
            palette,
            lang_id,
        ),
        MessageContent::Venue {
            latitude,
            longitude,
            title,
            address,
            provider,
            ..
        } => render_venue_card(
            *latitude,
            *longitude,
            title,
            address,
            provider.as_deref(),
            palette,
        ),
        MessageContent::WebPage {
            url,
            display_url,
            site_name,
            title,
            description,
            image_file_id,
            has_instant_view,
        } => {
            let wp_meta = WebPageMeta {
                url: url.clone(),
                site_name: site_name.clone().or_else(|| display_url.clone()),
                title: title.clone().unwrap_or_else(|| url.clone()),
                description: description.clone().unwrap_or_default(),
                thumb_url: image_file_id.clone(),
                has_instant_view: *has_instant_view,
            };
            let a_url = on_action.clone();
            let a_iv = on_action.clone();
            let a_rc = on_action.clone();
            let wp_url_rc = wp_meta.url.clone();
            div()
                .w_full()
                .min_w(px(0.0))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        a_rc(
                            this,
                            BubbleUiAction::OpenLinkContextMenu(
                                msg_id,
                                wp_url_rc.clone(),
                                ev.position,
                            ),
                            cx,
                        );
                    }),
                )
                .child(render_webpage_preview_card(
                    msg_id,
                    &wp_meta,
                    palette,
                    lang_id,
                    cx,
                    move |this, u, cx| a_url(this, BubbleUiAction::OpenWebUrl(u), cx),
                    move |this, u, t, cx| a_iv(this, BubbleUiAction::OpenInstantView(u, t), cx),
                ))
                .into_any_element()
        }
        MessageContent::Dice { emoji, value } => render_dice_card(emoji, *value, palette, lang_id),
        MessageContent::Todo(todo) => {
            let a_i = on_action.clone();
            render_todo_card(msg_id, todo, palette, lang_id, cx, move |this, ia, cx| {
                a_i(this, BubbleUiAction::Interactive(ia), cx);
            })
        }
        MessageContent::HtmlWidget { html, title, .. } => {
            let a_i = on_action.clone();
            let widget_url = meta.and_then(|m| m.html_widget_url.as_deref());
            render_html_widget_card(
                msg_id,
                html,
                title.as_deref(),
                widget_url,
                palette,
                lang_id,
                cx,
                move |this, ia, cx| a_i(this, BubbleUiAction::Interactive(ia), cx),
            )
        }
    }
}

/// Renders an OpenBot-aligned collapsible `任务 done/total` live checklist card (`TaskList.tsx`).
pub fn render_agent_plan_card<V: 'static>(
    msg_id: u64,
    plan: &AgentPlanCardModel,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let (done, total) = plan.progress_counts();
    let all_done = total > 0 && done >= total;
    let progress = if total > 0 {
        done as f32 / total as f32
    } else {
        0.0
    };
    let active_step_label = plan.active_step().map(|s| s.text.as_str());
    let fallback_title = plan
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if is_zh {
                "任务".to_string()
            } else {
                "Tasks".to_string()
            }
        });
    let header_title = if plan.collapsed {
        active_step_label
            .map(ToString::to_string)
            .unwrap_or(fallback_title)
    } else {
        fallback_title
    };

    let check_badge_bg = if palette.mode.is_dark() {
        rgb(0x454549)
    } else {
        rgb(0xD4D4D8)
    };
    let check_glyph_fg = if palette.mode.is_dark() {
        rgb(0x18181B)
    } else {
        rgb(0xFFFFFF)
    };
    let hover_bg = ob.hover();
    let act_toggle = on_action.clone();

    let header_icon: AnyElement = if all_done {
        div()
            .w(px(16.0))
            .h(px(16.0))
            .rounded_full()
            .bg(check_badge_bg)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_stage_icon(
                OpenBotStageIcon::Check,
                10.0,
                check_glyph_fg,
            ))
            .into_any_element()
    } else {
        render_radial_progress(progress, 16.0, ob.border_hairline(), ob.accent()).into_any_element()
    };

    let mut card = div()
        .id(SharedString::from(format!("agent-plan-card-{msg_id}")))
        .w_full()
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("agent-plan-header-{msg_id}")))
                .w_full()
                .px(px(13.0))
                .py(px(10.0))
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_toggle(this, BubbleUiAction::TogglePlanCard(msg_id), cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(header_icon)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(header_title),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_muted())
                                .child(format!("{done}/{total}")),
                        )
                        .child(openbot_stage_icon(
                            if plan.collapsed {
                                OpenBotStageIcon::ChevronRight
                            } else {
                                OpenBotStageIcon::ChevronDown
                            },
                            12.0,
                            ob.text_muted(),
                        )),
                ),
        );

    if !plan.collapsed && !plan.steps.is_empty() {
        let mut rows = div()
            .w_full()
            .px(px(13.0))
            .pb(px(11.0))
            .pt(px(2.0))
            .flex()
            .flex_col()
            .gap(px(7.0));
        for step in &plan.steps {
            let icon_el: AnyElement = match step.status {
                AgentPlanStepStatus::Completed => div()
                    .w(px(15.0))
                    .h(px(15.0))
                    .rounded_full()
                    .bg(check_badge_bg)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Check,
                        9.5,
                        check_glyph_fg,
                    ))
                    .into_any_element(),
                AgentPlanStepStatus::InProgress => div()
                    .w(px(15.0))
                    .h(px(15.0))
                    .rounded_full()
                    .border_2()
                    .border_color(ob.accent())
                    .flex_shrink_0()
                    .into_any_element(),
                AgentPlanStepStatus::Pending => div()
                    .w(px(15.0))
                    .h(px(15.0))
                    .rounded_full()
                    .border_1()
                    .border_color(ob.text_dim())
                    .flex_shrink_0()
                    .into_any_element(),
            };
            let is_done = step.status == AgentPlanStepStatus::Completed;
            let is_active = step.status == AgentPlanStepStatus::InProgress;
            rows = rows.child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().pt(px(2.0)).child(icon_el))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(13.0))
                            .line_height(relative(1.38))
                            .font_weight(if is_active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_done {
                                ob.text_muted()
                            } else if is_active {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .when(is_done, |el| el.line_through())
                            .child(step.text.clone()),
                    ),
            );
        }
        card = card.child(rows);
    }

    card.into_any_element()
}

fn render_bottom_meta_strip(
    msg: &MessageItemModel,
    meta: Option<&MessageRichMeta>,
    is_outgoing: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> AnyElement {
    let fg = if is_outgoing {
        palette.msg_out_date_fg
    } else {
        palette.msg_in_date_fg
    };
    let is_edited = matches!(
        msg.content,
        MessageContent::Text {
            is_edited: true,
            ..
        }
    ) || meta.and_then(|m| m.edit_date.as_ref()).is_some();
    let views = meta.and_then(|m| m.views_count);
    let post_author = meta
        .and_then(|m| m.post_author.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let is_zh = lang_id.starts_with("zh");
    let meta_font = px(palette.scaled_px(10.5));

    div()
        .mt(px(palette.scaled_px(3.0)))
        .w_full()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(palette.scaled_px(5.0)))
        .when_some(post_author, |el, author| {
            el.child(
                div()
                    .text_size(meta_font)
                    .italic()
                    .text_color(rgb(fg))
                    .child(format!("{author},")),
            )
        })
        .when_some(views, |el, vc| {
            let vlabel = if is_zh {
                format!("{} 次浏览", format_view_count(vc))
            } else {
                format!("{} views", format_view_count(vc))
            };
            el.child(div().text_size(meta_font).text_color(rgb(fg)).child(vlabel))
        })
        .when(is_edited, |el| {
            let elabel = if is_zh { "已编辑" } else { "edited" };
            el.child(
                div()
                    .text_size(meta_font)
                    .italic()
                    .text_color(rgb(fg))
                    .child(elabel),
            )
        })
        .child(
            div()
                .text_size(meta_font)
                .text_color(rgb(fg))
                .child(msg.timestamp.clone()),
        )
        .when(is_outgoing, |el| {
            let (icon, tint) = match msg.delivery_status {
                DeliveryStatus::Sending => (IconName::ClockSending, fg),
                DeliveryStatus::Sent => (IconName::CheckSingle, palette.check_sent_fg),
                DeliveryStatus::Read => (IconName::CheckDouble, palette.check_read_fg),
                DeliveryStatus::Failed => (IconName::Close, 0xFF453A),
            };
            el.child(tg_icon(icon, palette.scaled_px(13.0), tint))
        })
        .into_any_element()
}

fn first_provider_entry_from_error(raw: &str) -> &str {
    let lower = raw.to_ascii_lowercase();
    if let Some(pos) = lower.find("all providers exhausted:") {
        let rest = raw[pos + "all providers exhausted:".len()..].trim();
        return rest.split(" | ").next().unwrap_or(rest).trim();
    }
    raw.split(" | ").next().unwrap_or(raw).trim()
}

fn extract_failed_provider_from_error(raw: &str) -> (Option<String>, Option<String>) {
    // 1. Parse `All providers exhausted: <provider_id>/<model>: ...`
    let lower = raw.to_ascii_lowercase();
    if let Some(pos) = lower.find("all providers exhausted:") {
        let rest = raw[pos + "all providers exhausted:".len()..].trim();
        let first_entry = rest.split(" | ").next().unwrap_or(rest).trim();
        // Split `<provider_id>/<model>: <error>` — provider_id may contain `:` (e.g. `google_vertex:user@gmail.com`)
        let target_spec = first_entry.split(": ").next().unwrap_or(first_entry).trim();
        if let Some((pid, _model)) = target_spec.split_once('/') {
            let pid_clean = pid.trim();
            if !pid_clean.is_empty() && !pid_clean.contains(' ') {
                let kind_hint =
                    infer_subscription_kind(pid_clean, None).map(|k| k.as_str().to_string());
                return (Some(pid_clean.to_string()), kind_hint);
            }
        }
    }

    // 2. Heuristic detection for named subscriptions & OAuth endpoints
    if lower.contains("google_vertex")
        || lower.contains("google vertex")
        || lower.contains("oauth2.googleapis.com")
        || lower.contains("aiplatform.googleapis.com")
    {
        return (
            Some("google_vertex".to_string()),
            Some("google_vertex".to_string()),
        );
    }
    if lower.contains("codex")
        || lower.contains("chatgpt.com/backend-api")
        || lower.contains("auth.openai.com")
    {
        return (Some("codex".to_string()), Some("codex_chatgpt".to_string()));
    }
    if lower.contains("claude_code")
        || lower.contains("claude code")
        || lower.contains("api.anthropic.com")
    {
        return (
            Some("claude_code".to_string()),
            Some("claude_code".to_string()),
        );
    }
    if lower.contains("github_copilot") || lower.contains("copilot") {
        return (
            Some("github_copilot".to_string()),
            Some("github_copilot".to_string()),
        );
    }
    if lower.contains("gemini_code_assist") || lower.contains("antigravity") {
        return (
            Some("gemini_code_assist".to_string()),
            Some("gemini_code_assist".to_string()),
        );
    }
    (None, None)
}

fn friendly_provider_label_for_error(pid: Option<&str>, kind: Option<&str>) -> String {
    if let Some(sub_kind) = infer_subscription_kind(pid.unwrap_or(""), kind) {
        return match sub_kind {
            fabushi_harness::gateway::SubscriptionKind::CodexChatGpt => {
                "Codex / ChatGPT".to_string()
            }
            fabushi_harness::gateway::SubscriptionKind::GoogleVertex => {
                "Google Vertex AI".to_string()
            }
            fabushi_harness::gateway::SubscriptionKind::ClaudeCode => "Claude Code".to_string(),
            fabushi_harness::gateway::SubscriptionKind::GitHubCopilot => {
                "GitHub Copilot".to_string()
            }
            fabushi_harness::gateway::SubscriptionKind::GeminiCodeAssist => "Gemini".to_string(),
            fabushi_harness::gateway::SubscriptionKind::Antigravity => "Antigravity".to_string(),
            fabushi_harness::gateway::SubscriptionKind::GrokSuperGrok => "SuperGrok".to_string(),
            fabushi_harness::gateway::SubscriptionKind::FabushiCloud => "Fabushi Cloud".to_string(),
            fabushi_harness::gateway::SubscriptionKind::OpenCodeGo => "OpenCode Go".to_string(),
        };
    }
    pid.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "AI 服务商".to_string())
}

fn extract_protocol_error_snippet(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for marker in ["provider protocol error:", "provider upstream http 400:"] {
        if let Some(pos) = lower.find(marker) {
            let rest = raw[pos + marker.len()..].trim();
            let first = rest
                .split(" | ")
                .next()
                .unwrap_or(rest)
                .lines()
                .next()
                .unwrap_or(rest)
                .trim();
            if !first.is_empty() {
                return Some(first.chars().take(120).collect());
            }
        }
    }
    None
}

fn build_actionable_provider_reason(
    raw: &str,
    pid: Option<&str>,
    kind: Option<&str>,
    code: &str,
) -> String {
    let provider_lbl = friendly_provider_label_for_error(pid, kind);
    let lower = raw.to_ascii_lowercase();
    let supports_relogin = infer_subscription_kind(pid.unwrap_or(""), kind).is_some();
    match code {
        "oauth_invalid_grant" | "token_expired" | "oauth_refresh_failed" => {
            if supports_relogin {
                format!("{provider_lbl} 登录授权已过期或失效，点击下方「重新登录」即可恢复使用")
            } else {
                format!(
                    "{provider_lbl} 凭据已过期或失效，请点击「刷新激活」或前往「服务商设置」更新"
                )
            }
        }
        "unreachable" => {
            if lower.contains("oauth2.googleapis.com") || lower.contains("auth.openai.com") {
                format!(
                    "{provider_lbl} 刷新登录令牌时无法连接认证服务器（请检查网络/代理），恢复后点击「刷新激活」或「重新登录」"
                )
            } else {
                format!(
                    "{provider_lbl} 网络连接失败或超时（请检查网络/代理或本地服务），点击「刷新激活」重试"
                )
            }
        }
        "auth_401"
        | "auth_403"
        | "oauth_invalid_client"
        | "missing_credentials"
        | "auth_failed" => {
            if supports_relogin {
                format!("{provider_lbl} 认证失败或凭据无效，点击下方「重新登录」或「刷新激活」恢复")
            } else {
                format!(
                    "{provider_lbl} 认证失败（API Key 无效或权限不足），请前往「服务商设置」更新密钥"
                )
            }
        }
        "quota_exhausted" => {
            format!("{provider_lbl} 额度已用尽或处于配额冷却中，可稍后重试、点击「刷新激活」重置冷却或在顶部切换其他服务商")
        }
        "rate_limited" => {
            format!("{provider_lbl} 触发频率或配额限制 (429)，可稍后重试或在顶部切换其他可用服务商")
        }
        "model_not_found" => {
            format!("{provider_lbl} 未找到对应模型或项目无权访问 (404)，请在顶部切换其他可用模型或检查「服务商设置」")
        }
        "protocol_error" => {
            if let Some(detail) = extract_protocol_error_snippet(raw) {
                format!("{provider_lbl} 请求协议或上下文异常：{detail}")
            } else {
                format!("{provider_lbl} 请求协议或参数异常，请重试或压缩当前会话上下文")
            }
        }
        "upstream_error" => {
            format!("{provider_lbl} 上游服务暂时异常 (5xx)，请稍后重试或在顶部切换其他可用模型")
        }
        _ => {
            if supports_relogin {
                format!("{provider_lbl} 请求失败，可点击下方「重新登录」或「刷新激活」恢复服务")
            } else {
                format!("{provider_lbl} 请求失败，可点击「刷新激活」或在「服务商设置」检查配置")
            }
        }
    }
}

/// Detects raw JSON error walls (e.g. Gemini/OpenAI HTTP 400 tool-schema dumps) or prefixed
/// provider/tool failure cards and extracts a concise human summary + raw payload for OpenBot's
/// collapsible `AgentSteps` failed-step drawer (`UI-F10`).
pub fn extract_structured_error_payload(text: &str) -> Option<StructuredErrorCard> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    const ERROR_PREFIXES: [&str; 12] = [
        "⚠️ **执行失败",
        "⚠️ 执行失败",
        "⚠️ **AI 服务请求失败",
        "⚠️ **本地 AI 执行失败",
        "⚠️ **未配置可用的 AI 供应商",
        "⚠️ **无法启动 AI 回复",
        "⚠️ **执行异常",
        "⚠️ **AI Provider Request Failed",
        "⚠️ **AI Provider Not Ready",
        "⚠️ **Local AI Turn Failed",
        "PROVIDER_ERROR:",
        "tool_error:",
    ];

    let matched_prefix_with_leading: Option<(Option<String>, &str, &'static str)> = ERROR_PREFIXES
        .iter()
        .find(|p| trimmed.starts_with(**p))
        .copied()
        .map(|p| (None, trimmed, p))
        .or_else(|| {
            // Multi-step server bot replies prepend `🔧 **执行步骤**` / `💭 **思考过程**` before
            // `\n\n⚠️ **执行失败 (PROVIDER_ERROR)**：...`. Detect any line-anchored error section
            // so raw upstream JSON walls never spill into the chat bubble.
            let mut offset = 0usize;
            for line in trimmed.split('\n') {
                let line_trimmed = line.trim_start();
                if offset > 0 {
                    if let Some(&prefix) = ERROR_PREFIXES
                        .iter()
                        .find(|p| line_trimmed.starts_with(**p))
                    {
                        let leading = trimmed[..offset].trim();
                        let err_slice = trimmed[offset..].trim_start();
                        let leading_opt = (!leading.is_empty()).then(|| leading.to_string());
                        return Some((leading_opt, err_slice, prefix));
                    }
                }
                offset += line.len() + 1;
            }
            None
        });

    let extract_json_reason = |val: &serde_json::Value| -> Option<String> {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
        {
            return Some(msg.lines().next().unwrap_or(msg).trim().to_string());
        }
        if let Some(msg) = val.get("message").and_then(|v| v.as_str()) {
            return Some(msg.lines().next().unwrap_or(msg).trim().to_string());
        }
        if let Some(arr) = val
            .get("error")
            .and_then(|e| e.get("details"))
            .and_then(|d| d.as_array())
        {
            for item in arr {
                if let Some(viols) = item.get("fieldViolations").and_then(|v| v.as_array()) {
                    if let Some(desc) = viols
                        .first()
                        .and_then(|v| v.get("description"))
                        .and_then(|v| v.as_str())
                    {
                        return Some(desc.trim().to_string());
                    }
                }
            }
        }
        if let Some(desc) = val.get("description").and_then(|v| v.as_str()) {
            return Some(desc.trim().to_string());
        }
        None
    };

    // Case 1: Pure raw JSON error object or array
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let has_err_shape = val.get("error").is_some()
                || val.get("fieldViolations").is_some()
                || val.get("violations").is_some()
                || val.get("status").and_then(|v| v.as_str()).is_some_and(|s| {
                    s.eq_ignore_ascii_case("INVALID_ARGUMENT")
                        || s.eq_ignore_ascii_case("ERROR")
                        || s.eq_ignore_ascii_case("FAILED_PRECONDITION")
                })
                || trimmed.contains("function_declarations")
                || trimmed.contains("invalid_request_error");
            if has_err_shape {
                let reason = extract_json_reason(&val).unwrap_or_else(|| {
                    "Model provider returned a structured error payload".to_string()
                });
                let short_reason: String = reason.chars().take(120).collect();
                return Some(StructuredErrorCard {
                    summary_title: "执行失败".to_string(),
                    concise_reason: short_reason,
                    raw_payload: trimmed.to_string(),
                    leading_context: None,
                    is_json: true,
                    is_provider_error: false,
                    is_provider_auth_error: false,
                    failed_provider_id: None,
                    failed_provider_kind: None,
                    unavailable_code: None,
                });
            }
        } else {
            let line_count = trimmed.lines().count();
            let key_hits = [
                "\"error\"",
                "\"violations\"",
                "\"fieldViolations\"",
                "\"function_declarations\"",
                "\"invalid_request_error\"",
                "\"description\"",
                "\"status\"",
            ]
            .iter()
            .filter(|k| trimmed.contains(**k))
            .count();
            if line_count >= 4 && key_hits >= 2 {
                return Some(StructuredErrorCard {
                    summary_title: "执行失败".to_string(),
                    concise_reason: "Model provider returned an invalid request payload"
                        .to_string(),
                    raw_payload: trimmed.to_string(),
                    leading_context: None,
                    is_json: true,
                    is_provider_error: false,
                    is_provider_auth_error: false,
                    failed_provider_id: None,
                    failed_provider_kind: None,
                    unavailable_code: None,
                });
            }
        }
    }

    // Case 2: Prefixed provider/tool failure card containing JSON / HTTP error traces / provider auth or request failures
    if let Some((leading_context, err_text, prefix)) = matched_prefix_with_leading {
        let lower = err_text.to_ascii_lowercase();
        let primary_entry = first_provider_entry_from_error(err_text);
        let primary_lower = primary_entry.to_ascii_lowercase();
        let has_embedded_json = err_text.contains('{') && err_text.contains('}');
        let has_http_trace = err_text.contains("HTTP 4")
            || err_text.contains("HTTP 5")
            || err_text.contains("status=")
            || err_text.contains("fieldViolations")
            || err_text.contains("function_declarations");
        let has_explicit_auth_signal = primary_lower.contains("provider authentication error")
            || primary_lower.contains("invalid_grant")
            || primary_lower.contains("oauth token refresh failed")
            || primary_lower.contains("token refresh failed")
            || primary_lower.contains("refresh_token_reused")
            || primary_lower.contains("token expired")
            || primary_lower.contains("401 unauthorized")
            || primary_lower.contains("http 401")
            || primary_lower.contains("http 403")
            || primary_lower.contains("authentication_error")
            || primary_lower.contains("invalid api key")
            || primary_lower.contains("missing api key");
        let is_quota_exhausted = !has_explicit_auth_signal
            && (primary_lower.contains("quota_rest")
                || primary_lower.contains("credit_rest")
                || primary_lower.contains("usage_limit")
                || primary_lower.contains("usage limit")
                || primary_lower.contains("insufficient_quota")
                || primary_lower.contains("quota exceeded")
                || primary_lower.contains("credit balance"));
        let is_rate_limited = !has_explicit_auth_signal
            && !is_quota_exhausted
            && (primary_lower.contains("http 429")
                || primary_lower.contains("rate limited")
                || primary_lower.contains("rate_limit_error")
                || primary_lower.contains("rate_limit_exceeded")
                || primary_lower.contains("resource_exhausted")
                || primary_lower.contains("rate_rest")
                || primary_lower.contains("overload_rest")
                || primary_lower.contains("skipped in cooldown")
                || primary_lower.contains("too many requests"));
        let is_model_not_found = !has_explicit_auth_signal
            && !is_quota_exhausted
            && !is_rate_limited
            && (primary_lower.contains("http 404")
                || primary_lower.contains("was not found")
                || primary_lower.contains("model not found")
                || primary_lower.contains("\"not_found\""));
        let is_protocol_or_bad_request = !has_explicit_auth_signal
            && !is_quota_exhausted
            && !is_rate_limited
            && !is_model_not_found
            && (primary_lower.contains("provider protocol error")
                || primary_lower.contains("no tool output found")
                || primary_lower.contains("no tool call found")
                || primary_lower.contains("provider upstream http 400")
                || primary_lower.contains("invalid_request_error")
                || primary_lower.contains("context_length_exceeded")
                || primary_lower.contains("maximum context length"));
        let is_upstream_5xx = !has_explicit_auth_signal
            && !is_quota_exhausted
            && !is_rate_limited
            && !is_model_not_found
            && !is_protocol_or_bad_request
            && (primary_lower.contains("provider upstream http 5")
                || primary_lower.contains("http 500")
                || primary_lower.contains("http 502")
                || primary_lower.contains("http 503")
                || primary_lower.contains("http 504")
                || primary_lower.contains("service unavailable")
                || primary_lower.contains("overloaded"));
        let is_provider_auth_error = has_explicit_auth_signal
            || (lower.contains("provider_error")
                && !is_quota_exhausted
                && !is_rate_limited
                && !is_model_not_found
                && !is_protocol_or_bad_request
                && !is_upstream_5xx);
        let is_provider_prefix = matches!(
            prefix,
            "⚠️ **AI 服务请求失败"
                | "⚠️ **AI Provider Request Failed"
                | "⚠️ **未配置可用的 AI 供应商"
                | "⚠️ **AI Provider Not Ready"
                | "PROVIDER_ERROR:"
        );
        let is_provider_error = is_provider_prefix
            || is_provider_auth_error
            || lower.contains("all providers exhausted")
            || lower.contains("provider protocol error")
            || lower.contains("provider transport error")
            || lower.contains("provider rate limited")
            || lower.contains("provider upstream http");

        if has_embedded_json
            || has_http_trace
            || is_provider_error
            || err_text.chars().count() > 180
        {
            let title_line = err_text
                .lines()
                .next()
                .unwrap_or(prefix)
                .replace("⚠️", "")
                .replace("**", "")
                .trim()
                .to_string();
            let summary_title = title_line
                .split(&['：', ':'][..])
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("执行失败")
                .to_string();

            let (failed_provider_id, failed_provider_kind) = if is_provider_error {
                extract_failed_provider_from_error(err_text)
            } else {
                (None, None)
            };

            let unavailable_code = if is_provider_error {
                if is_quota_exhausted {
                    Some("quota_exhausted".to_string())
                } else if is_rate_limited {
                    Some("rate_limited".to_string())
                } else if is_model_not_found {
                    Some("model_not_found".to_string())
                } else if is_protocol_or_bad_request {
                    Some("protocol_error".to_string())
                } else if is_upstream_5xx {
                    Some("upstream_error".to_string())
                } else {
                    Some(
                        gpui_telegram_agent::hermes::providers::classify_provider_auth_error_code(
                            primary_entry,
                        )
                        .to_string(),
                    )
                }
            } else {
                None
            };

            let mut concise = String::new();
            let prefer_actionable_provider_reason = is_provider_error
                && matches!(
                    unavailable_code.as_deref(),
                    Some(
                        "quota_exhausted"
                            | "rate_limited"
                            | "model_not_found"
                            | "upstream_error"
                            | "oauth_invalid_grant"
                            | "token_expired"
                            | "oauth_refresh_failed"
                            | "unreachable"
                    )
                );
            if prefer_actionable_provider_reason {
                if let Some(ref code) = unavailable_code {
                    concise = build_actionable_provider_reason(
                        primary_entry,
                        failed_provider_id.as_deref(),
                        failed_provider_kind.as_deref(),
                        code,
                    );
                }
            }
            if concise.is_empty() {
                for slice in [primary_entry, err_text] {
                    if let (Some(j_start), Some(j_end)) = (slice.find('{'), slice.rfind('}')) {
                        if j_start < j_end {
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(
                                &slice[j_start..=j_end],
                            ) {
                                if let Some(r) = extract_json_reason(&val) {
                                    concise = r;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if concise.is_empty() && is_provider_error {
                if let Some(ref code) = unavailable_code {
                    concise = build_actionable_provider_reason(
                        primary_entry,
                        failed_provider_id.as_deref(),
                        failed_provider_kind.as_deref(),
                        code,
                    );
                }
            }
            if concise.is_empty() {
                let after_colon = title_line
                    .split_once('：')
                    .or_else(|| title_line.split_once(':'))
                    .map(|(_, rest)| rest.trim())
                    .unwrap_or("");
                if !after_colon.is_empty() && !after_colon.starts_with('{') {
                    concise = after_colon.to_string();
                } else if let Some(body_line) = err_text
                    .lines()
                    .skip(1)
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                {
                    concise = body_line.to_string();
                } else {
                    concise = "Provider or tool call returned an error response".to_string();
                }
            }
            let concise_reason: String = concise.chars().take(160).collect();
            return Some(StructuredErrorCard {
                summary_title,
                concise_reason,
                raw_payload: err_text.to_string(),
                leading_context,
                is_json: has_embedded_json,
                is_provider_error,
                is_provider_auth_error,
                failed_provider_id,
                failed_provider_kind,
                unavailable_code,
            });
        }
    }

    None
}

fn render_structured_error_step_card<V: 'static>(
    msg_id: u64,
    err: &StructuredErrorCard,
    expanded: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, BubbleUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let a_toggle = on_action.clone();
    let a_copy = on_action.clone();
    let raw_copy = err.raw_payload.clone();
    let hover_bg = ob.hover();
    let bg_control = ob.bg_control();
    let border_strong = ob.border_strong_hairline();
    let cta_bg = ob.surface_light();
    let cta_fg = ob.text_on_light();

    let is_non_auth_request_err = matches!(
        err.unavailable_code.as_deref(),
        Some(
            "quota_exhausted"
                | "model_not_found"
                | "protocol_error"
                | "upstream_error"
                | "rate_limited"
        )
    );
    let recovery_opt = err.is_provider_error.then(|| {
        let pid = err.failed_provider_id.as_deref().unwrap_or("");
        let kind = err.failed_provider_kind.as_deref();
        let is_sub = infer_subscription_kind(pid, kind).is_some();
        classify_provider_recovery(
            pid,
            kind,
            is_sub,
            err.unavailable_code.as_deref(),
            Some(&err.raw_payload),
        )
    });

    let (badge_bg, badge_fg, card_border, badge_lbl): (gpui::Hsla, gpui::Rgba, gpui::Hsla, &str) =
        match recovery_opt.as_ref().map(|r| r.tone) {
            Some(UnavailableBadgeTone::Expired) if !is_non_auth_request_err => (
                gpui::hsla(0.09, 0.85, 0.50, 0.16),
                gpui::rgb(0xF59E0B),
                gpui::hsla(0.09, 0.85, 0.50, 0.42),
                tr_str(lang_id, "已过期", "Expired"),
            ),
            Some(UnavailableBadgeTone::Network) if !is_non_auth_request_err => (
                gpui::hsla(0.58, 0.72, 0.52, 0.16),
                gpui::rgb(0x38BDF8),
                gpui::hsla(0.58, 0.72, 0.52, 0.42),
                tr_str(lang_id, "无法连接", "Unreachable"),
            ),
            _ => (
                ob.rgba("--openbot-danger-soft")
                    .unwrap_or_else(|| TdesktopThemePalette::rgba_with_alpha(palette.danger, 0.14))
                    .into(),
                ob.danger(),
                ob.rgba("--openbot-danger-border")
                    .unwrap_or_else(|| ob.danger())
                    .into(),
                if err.is_provider_auth_error {
                    tr_str(lang_id, "认证失败", "Auth Failed")
                } else {
                    tr_str(lang_id, "失败", "Failed")
                },
            ),
        };

    let recovery_bar = recovery_opt.map(|recovery| {
        let show_relogin_cta = recovery.supports_browser_relogin && !is_non_auth_request_err;
        let pid_opt = err.failed_provider_id.clone();
        let kind_hint = err
            .failed_provider_kind
            .clone()
            .or_else(|| recovery.subscription_kind.map(|k| k.as_str().to_string()));
        let provider_label =
            friendly_provider_label_for_error(pid_opt.as_deref(), kind_hint.as_deref());
        let on_reauth = on_action.clone();
        let on_refresh = on_action.clone();
        let on_settings = on_action.clone();
        let pid_reauth = pid_opt
            .clone()
            .or_else(|| kind_hint.clone())
            .unwrap_or_default();
        let pid_refresh = pid_opt.clone();
        let pid_settings = pid_opt.clone();

        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .pt(px(2.0))
            .when(show_relogin_cta && !pid_reauth.is_empty(), |row| {
                let kh = kind_hint.clone();
                let pr = pid_reauth.clone();
                let relogin_label = if lang_id.starts_with("zh") {
                    format!("重新登录 {provider_label}")
                } else {
                    format!("Re-login {provider_label}")
                };
                row.child(
                    div()
                        .id(("agent-step-error-reauth", msg_id))
                        .cursor_pointer()
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.5))
                        .bg(cta_bg)
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cta_fg)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_reauth(
                                    this,
                                    BubbleUiAction::ReauthenticateProvider {
                                        provider_id: pr.clone(),
                                        kind_hint: kh.clone(),
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(relogin_label),
                )
            })
            .child(
                div()
                    .id(("agent-step-error-refresh", msg_id))
                    .cursor_pointer()
                    .h(px(26.0))
                    .px(px(9.0))
                    .rounded(px(6.5))
                    .bg(if show_relogin_cta { bg_control } else { cta_bg })
                    .when(show_relogin_cta, |el| {
                        el.border_1()
                            .border_color(border_strong)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if show_relogin_cta {
                        ob.text_primary()
                    } else {
                        cta_fg
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let act = match pid_refresh.clone() {
                                Some(pid) if !pid.trim().is_empty() => {
                                    BubbleUiAction::RefreshAndActivateProvider(pid)
                                }
                                _ => BubbleUiAction::RefreshAiProviders,
                            };
                            on_refresh(this, act, cx);
                        }),
                    )
                    .child(if pid_opt.is_some() {
                        tr_str(lang_id, "刷新激活", "Refresh & Activate")
                    } else {
                        tr_str(lang_id, "刷新服务商", "Refresh Providers")
                    }),
            )
            .child(
                div()
                    .id(("agent-step-error-settings", msg_id))
                    .cursor_pointer()
                    .h(px(26.0))
                    .px(px(9.0))
                    .rounded(px(6.5))
                    .bg(bg_control)
                    .border_1()
                    .border_color(border_strong)
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_settings(
                                this,
                                BubbleUiAction::OpenAiProvidersSettings(pid_settings.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang_id, "服务商设置", "Provider Settings")),
            )
    });

    div()
        .id(SharedString::from(format!(
            "agent-step-error-card-{}",
            msg_id
        )))
        .w_full()
        .min_w(px(0.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(card_border)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(badge_bg)
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::AlertCircle,
                            12.0,
                            badge_fg,
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(badge_fg)
                                .child(badge_lbl),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(err.summary_title.clone()),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.5))
                .line_height(px(17.5))
                .text_color(ob.text_secondary())
                .child(err.concise_reason.clone()),
        )
        .when_some(recovery_bar, |col, bar| col.child(bar))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .id(("agent-step-error-toggle", msg_id))
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_toggle(this, BubbleUiAction::ToggleErrorDetails(msg_id), cx);
                            }),
                        )
                        .child(openbot_stage_icon(
                            if expanded {
                                OpenBotStageIcon::ChevronDown
                            } else {
                                OpenBotStageIcon::ChevronRight
                            },
                            12.0,
                            ob.text_muted(),
                        ))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(openbot_error_drawer_btn_label(expanded, lang_id)),
                        ),
                )
                .when(expanded, |row| {
                    row.child(
                        div()
                            .id(("agent-step-error-copy", msg_id))
                            .h(px(24.0))
                            .px(px(7.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_copy(this, BubbleUiAction::CopyRawText(raw_copy.clone()), cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Copy,
                                12.0,
                                ob.text_muted(),
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(tr_str(lang_id, "复制", "Copy")),
                            ),
                    )
                }),
        )
        .when(expanded, |col| {
            col.child(
                div()
                    .id(SharedString::from(format!(
                        "agent-step-error-pre-{}",
                        msg_id
                    )))
                    .w_full()
                    .max_h(px(OPENBOT_ERROR_PRE_MAX_HEIGHT_PX))
                    .overflow_y_scroll()
                    .rounded(px(4.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .line_height(px(16.5))
                    .text_color(ob.text_secondary())
                    .child(err.raw_payload.clone()),
            )
        })
        .into_any_element()
}

/// Renders an OpenBot collapsible `AgentStepList` (`max_h: 220px`, Sparkles/Puzzle/Brain/Alert icons).
pub fn render_openbot_agent_step_list(
    scope_id: u64,
    steps: &[AgentStepEntry],
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let mut list = div()
        .id(SharedString::from(format!(
            "openbot-agent-steps-{}",
            scope_id
        )))
        .mt(px(4.0))
        .w_full()
        .max_w(px(640.0))
        .max_h(px(STEPS_MAX_HEIGHT))
        .overflow_y_scroll()
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(5.0));

    let last_idx = steps.len().saturating_sub(1);
    for (step_idx, step) in steps.iter().enumerate() {
        let is_active_progress = step.kind == AgentStepKind::Progress
            && !step.failed
            && step.duration_ms.is_none()
            && step_idx == last_idx;
        let is_completed_progress =
            step.kind == AgentStepKind::Progress && !step.failed && step.duration_ms.is_some();
        let (icon_kind, icon_color) = if step.failed {
            (OpenBotStageIcon::AlertCircle, ob.danger())
        } else if is_active_progress {
            (OpenBotStageIcon::Puzzle, ob.accent())
        } else if is_completed_progress {
            (OpenBotStageIcon::Check, ob.text_muted())
        } else {
            match step.kind {
                AgentStepKind::Thinking => (OpenBotStageIcon::Sparkles, ob.text_muted()),
                AgentStepKind::Progress => (OpenBotStageIcon::Puzzle, ob.text_muted()),
                AgentStepKind::Memory | AgentStepKind::MemorySummary => {
                    (OpenBotStageIcon::Brain, ob.text_muted())
                }
            }
        };
        let is_thinking = step.kind == AgentStepKind::Thinking;
        let is_strike = step.is_strikethrough_memory();
        let detail_opt = step
            .detail
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty() && *d != step.label.trim())
            .map(ToString::to_string);
        let duration_label = if let Some(ms) = step.duration_ms {
            Some(if ms >= 1000 {
                format!("{:.1}s", ms as f32 / 1000.0)
            } else if ms > 0 {
                format!("{ms}ms")
            } else {
                "<1ms".to_string()
            })
        } else if is_active_progress {
            Some(if is_zh { "进行中…" } else { "Running…" }.to_string())
        } else {
            None
        };
        list = list.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(openbot_stage_icon(icon_kind, 12.5, icon_color))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.0))
                                .when(is_thinking, |el| el.italic())
                                .when(is_strike, |el| el.line_through())
                                .when(is_active_progress, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(if step.failed {
                                    ob.danger()
                                } else if is_active_progress {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .child(step.label.clone()),
                        )
                        .when_some(duration_label, |row, d_lbl| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.0))
                                    .text_color(if is_active_progress {
                                        ob.accent()
                                    } else {
                                        ob.text_dim()
                                    })
                                    .child(d_lbl),
                            )
                        }),
                )
                .when_some(detail_opt, |col, detail| {
                    col.child(
                        div()
                            .ml(px(18.0))
                            .w_full()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.0))
                            .text_color(ob.text_dim())
                            .child(detail),
                    )
                })
                .when_some(
                    step.stderr.as_ref().filter(|s| !s.trim().is_empty()),
                    |col, stderr| {
                        col.child(
                            div()
                                .id(SharedString::from(format!(
                                    "agent-step-stderr-{}-{}",
                                    scope_id, step_idx
                                )))
                                .ml(px(18.0))
                                .max_h(px(120.0))
                                .overflow_y_scroll()
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .px(px(6.0))
                                .py(px(4.0))
                                .text_size(px(11.0))
                                .text_color(ob.danger())
                                .child(stderr.clone()),
                        )
                    },
                ),
        );
    }

    list.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn extracts_raw_gemini_json_error_wall_into_collapsible_card() {
        let raw = r#"{
  "error": {
    "code": 400,
    "message": "Invalid JSON payload received. Unknown name \"additionalProperties\" at 'tools[0].function_declarations[0].parameters'",
    "status": "INVALID_ARGUMENT",
    "details": [{
      "fieldViolations": [{
        "field": "tools[0].function_declarations[0].parameters",
        "description": "Invalid JSON payload received."
      }]
    }]
  }
}"#;
        let card = extract_structured_error_payload(raw).expect("must detect raw JSON error wall");
        assert!(card.is_json);
        assert!(card.concise_reason.contains("Invalid JSON payload"));
        assert_eq!(card.raw_payload, raw);
    }

    #[std::prelude::v1::test]
    fn extracts_prefixed_hermes_provider_error_card() {
        let raw = "⚠️ **执行失败 (400)**：{\"error\":{\"message\":\"Bad request on tool schema\",\"status\":\"INVALID_ARGUMENT\"}}";
        let card =
            extract_structured_error_payload(raw).expect("must detect prefixed provider error");
        assert!(card.is_json);
        assert_eq!(card.summary_title, "执行失败 (400)");
        assert_eq!(card.concise_reason, "Bad request on tool schema");
    }

    #[std::prelude::v1::test]
    fn ignores_normal_assistant_prose_and_short_json() {
        assert!(extract_structured_error_payload("Hello! Here is your summary.").is_none());
        assert!(extract_structured_error_payload("{\"hello\": \"world\"}").is_none());
    }

    #[std::prelude::v1::test]
    fn extracts_vertex_and_codex_provider_errors_with_actionable_recovery() {
        let vertex_invalid_grant = "⚠️ **执行失败 (PROVIDER_ERROR)**：Provider authentication error: Google Vertex AI OAuth token refresh failed: OAuth error (400 Bad Request): invalid_grant: Bad Request";
        let card1 = extract_structured_error_payload(vertex_invalid_grant)
            .expect("short invalid_grant PROVIDER_ERROR must render as recoverable card");
        assert!(card1.is_provider_error);
        assert!(card1.is_provider_auth_error);
        assert_eq!(card1.failed_provider_id.as_deref(), Some("google_vertex"));
        assert_eq!(card1.failed_provider_kind.as_deref(), Some("google_vertex"));
        assert_eq!(
            card1.unavailable_code.as_deref(),
            Some("oauth_invalid_grant")
        );
        assert!(
            card1.concise_reason.contains("重新登录"),
            "expected re-login hint, got: {}",
            card1.concise_reason
        );

        let vertex_net = "⚠️ **AI 服务请求失败**\n\nAll providers exhausted: google_vertex:bhrum21@gmail.com/gpt-6.2-sol: Provider authentication error: Google Vertex AI OAuth token refresh failed: HTTP error: error sending request for url (https://oauth2.googleapis.com/token)";
        let card2 = extract_structured_error_payload(vertex_net).expect(
            "All providers exhausted Vertex network failure must render as recoverable card",
        );
        assert!(card2.is_provider_error);
        assert_eq!(
            card2.failed_provider_id.as_deref(),
            Some("google_vertex:bhrum21@gmail.com")
        );
        assert_eq!(card2.failed_provider_kind.as_deref(), Some("google_vertex"));
        assert_eq!(card2.unavailable_code.as_deref(), Some("unreachable"));
        assert!(
            card2.concise_reason.contains("刷新激活"),
            "expected refresh hint, got: {}",
            card2.concise_reason
        );

        let codex_expired = "⚠️ **AI 服务请求失败**\n\nAll providers exhausted: codex:alice@example.com/gpt-6.2-sol: Provider authentication error: Codex OAuth token refresh failed: HTTP 401";
        let card3 = extract_structured_error_payload(codex_expired)
            .expect("Codex failure must extract codex provider ID and recovery guidance");
        assert!(card3.is_provider_error);
        assert!(card3.is_provider_auth_error);
        assert_eq!(
            card3.failed_provider_id.as_deref(),
            Some("codex:alice@example.com")
        );
        assert_eq!(card3.failed_provider_kind.as_deref(), Some("codex_chatgpt"));
        assert!(
            card3.concise_reason.contains("重新登录"),
            "expected re-login hint for Codex, got: {}",
            card3.concise_reason
        );

        let multistep_vertex_429 = "🔧 **执行步骤 (3/3)**\n1. ✅ `tool_describe` (`file`) · 9ms\n2. ✅ `tool_search` (`send document file upload chat`) · 8ms\n3. ✅ `read_file` (`僧伽吒经_全四卷完整原文.txt`) · 9ms\n\n⚠️ **执行失败 (PROVIDER_ERROR)**：All providers exhausted: google_vertex:bhrum21@gmail.com/gemini-4-neon: Provider rate limited (HTTP 429): {\n  \"error\": {\n    \"code\": 429,\n    \"message\": \"Resource exhausted. Please try again later.\",\n    \"status\": \"RESOURCE_EXHAUSTED\"\n  }\n} | google_vertex:bhrum21@gmail.com/gemini-4-hydrogen: Provider rate limited (HTTP 429): {\n  \"error\": {\n    \"code\": 429,\n    \"message\": \"Resource exhausted. Please try again later.\",\n    \"status\": \"RESOURCE_EXHAUSTED\"\n  }\n}";
        let card4 = extract_structured_error_payload(multistep_vertex_429)
            .expect("multi-step Vertex 429 PROVIDER_ERROR must collapse into structured error card");
        assert!(card4.is_provider_error);
        assert!(!card4.is_provider_auth_error);
        assert_eq!(card4.unavailable_code.as_deref(), Some("rate_limited"));
        assert_eq!(
            card4.failed_provider_id.as_deref(),
            Some("google_vertex:bhrum21@gmail.com")
        );
        assert_eq!(card4.failed_provider_kind.as_deref(), Some("google_vertex"));
        let leading = card4
            .leading_context
            .as_deref()
            .expect("leading execution steps must be preserved above error card");
        assert!(leading.contains("执行步骤 (3/3)"));
        assert!(leading.contains("read_file"));
        assert!(
            card4.concise_reason.contains("Google Vertex AI") && card4.concise_reason.contains("429"),
            "expected concise localized Vertex 429 reason, got: {}",
            card4.concise_reason
        );
        assert!(
            !card4.raw_payload.contains("执行步骤"),
            "raw_payload should isolate the error block without duplicating leading steps"
        );

        let codex_protocol_err = "⚠️ **AI 服务请求失败**\n\nAll providers exhausted: codex:rickloveharry@gmail.com/gpt-6.2-sol: Provider protocol error: No tool output found for function call call_683f9a5ee2ad48a5921b715d41a9a37a. | codex:rickloveharry@gmail.com/gpt-4o: Provider upstream HTTP 400: unsupported model";
        let card4 = extract_structured_error_payload(codex_protocol_err)
            .expect("Codex protocol error must render as structured card");
        assert!(card4.is_provider_error);
        assert!(
            !card4.is_provider_auth_error,
            "Protocol error must NOT be misclassified as an authentication failure"
        );
        assert_eq!(card4.unavailable_code.as_deref(), Some("protocol_error"));
        assert!(
            !card4.concise_reason.contains("认证失败"),
            "Protocol error copy must NOT claim auth failed: {}",
            card4.concise_reason
        );
        assert!(
            card4.concise_reason.contains("No tool output found"),
            "Protocol error copy should surface the actual protocol reason: {}",
            card4.concise_reason
        );

        let quota_cooldown_with_fallback_404 = "⚠️ **AI 服务请求失败**\n\nAll providers exhausted: codex:alice@example.com/gpt-6.2-sol: skipped in cooldown (quota_rest, 3540s remaining; HTTP 429: You've reached your usage limit) | fabushi/fabushi-free-coder: Provider upstream HTTP 404: {\"error\":{\"code\":404,\"message\":\"Publisher model was not found\"}}";
        let card5 = extract_structured_error_payload(quota_cooldown_with_fallback_404)
            .expect("quota cooldown primary with secondary 404 must render cleanly");
        assert!(card5.is_provider_error);
        assert!(!card5.is_provider_auth_error);
        assert_eq!(
            card5.failed_provider_id.as_deref(),
            Some("codex:alice@example.com")
        );
        assert_eq!(card5.failed_provider_kind.as_deref(), Some("codex_chatgpt"));
        assert_eq!(card5.unavailable_code.as_deref(), Some("quota_exhausted"));
        assert!(
            card5.concise_reason.contains("Codex / ChatGPT")
                && card5.concise_reason.contains("额度已用尽"),
            "primary quota cooldown must drive summary instead of secondary 404 JSON: {}",
            card5.concise_reason
        );
        assert!(
            !card5.concise_reason.contains("Publisher model"),
            "secondary fallback 404 JSON must not hijack primary error summary: {}",
            card5.concise_reason
        );

        let vertex_404 = "⚠️ **AI 服务请求失败**\n\nAll providers exhausted: google_vertex:bhrum21@gmail.com/gemini-2.5-flash: Provider upstream HTTP 404: {\"error\":{\"code\":404,\"message\":\"Publisher model `projects/p/locations/global/publishers/google/models/gemini-2.5-flash` was not found\",\"status\":\"NOT_FOUND\"}}";
        let card6 = extract_structured_error_payload(vertex_404)
            .expect("Vertex 404 must classify as model_not_found");
        assert!(card6.is_provider_error);
        assert!(!card6.is_provider_auth_error);
        assert_eq!(card6.unavailable_code.as_deref(), Some("model_not_found"));
        assert!(
            card6.concise_reason.contains("Google Vertex AI") && card6.concise_reason.contains("404"),
            "404 card must show localized model-not-found hint: {}",
            card6.concise_reason
        );
    }

    #[std::prelude::v1::test]
    fn group_message_layout_guards_empty_and_oob_index_and_bubble_derives_retry() {
        let fallback = compute_group_message_layout(&[], 0, None, None);
        assert_eq!(
            fallback.author_label,
            crate::views::openbot::channel_view::UNAVAILABLE_CHANNEL_AUTHOR_LABEL
        );
        assert!(!fallback.author_avatar_clickable);
        assert!(!fallback.author_name_clickable);

        let pal = TdesktopThemePalette::build_openbot(
            crate::theme::TdesktopThemeMode::Night,
            0x007CF7,
            14,
            16,
        );
        let failed_msg = MessageItemModel {
            id: 42,
            sender_id: 1,
            sender_name: "Me".to_string(),
            avatar_initials: "ME".to_string(),
            avatar_color: 0x007CF7,
            direction: MessageDirection::Outgoing,
            timestamp: "10:02".to_string(),
            content: MessageContent::Text {
                text: "Retry me".to_string(),
                is_edited: false,
            },
            delivery_status: DeliveryStatus::Failed,
            is_pinned: false,
            reply_to: None,
            reactions: Vec::new(),
            bot_keyboard: None,
        };
        let oob = compute_group_message_layout(&[failed_msg.clone()], 9, None, None);
        assert_eq!(
            oob.author_label,
            crate::views::openbot::channel_view::UNAVAILABLE_CHANNEL_AUTHOR_LABEL
        );
        let grp = BubbleGroupLayout {
            attached_to_prev: false,
            attached_to_next: false,
            show_sender_name: false,
            show_bottom_avatar: false,
            show_tail: false,
            reserve_avatar_column: false,
        };
        let layout_failed =
            compute_openbot_bubble_layout(&failed_msg, grp, false, false, &pal, "en");
        assert!(layout_failed.pending_error_retry);

        let mut sent_msg = failed_msg;
        sent_msg.delivery_status = DeliveryStatus::Read;
        let layout_sent = compute_openbot_bubble_layout(&sent_msg, grp, false, false, &pal, "en");
        assert!(!layout_sent.pending_error_retry);
    }

    #[std::prelude::v1::test]
    fn compute_media_definite_widths_pins_media_bubbles_and_clamps_narrow_viewports() {
        let photo = MessageContent::Media {
            media_type: crate::views::stage::cards::MediaType::Photo,
            url: "file:///tmp/shot.png".to_string(),
            width: 1200,
            height: 800,
            duration_secs: None,
            file_size_bytes: 120_000,
            caption: Some("帮我分析这张图里的错误原因".to_string()),
            is_streaming: false,
        };
        // Apple full-bleed media (h_pad = 0): bubble_w == inner_w == 340
        assert_eq!(
            compute_media_definite_widths(&photo, None, true, true, 12.0, 520.0),
            Some((340.0, 340.0))
        );
        // Apple non-fullbleed media (h_pad = 24): inner_w = 340, bubble_w = 364
        assert_eq!(
            compute_media_definite_widths(&photo, None, false, true, 12.0, 520.0),
            Some((340.0, 364.0))
        );
        // Narrow viewport clamping (eff_max_w = 240, classic h_pad = 24): max_inner = 216
        assert_eq!(
            compute_media_definite_widths(&photo, None, false, false, 12.0, 240.0),
            Some((216.0, 240.0))
        );

        let album = MessageContent::Album {
            items: Vec::new(),
            caption: Some("2 photos".to_string()),
        };
        assert_eq!(
            compute_media_definite_widths(&album, None, true, true, 12.0, 520.0),
            Some((325.0, 325.0))
        );

        let anim = MessageContent::Animation {
            file_id: "anim_1".to_string(),
            width: 320,
            height: 240,
            duration_secs: 4,
            mime_type: "image/gif".to_string(),
            caption: None,
        };
        assert_eq!(
            compute_media_definite_widths(&anim, None, true, true, 12.0, 520.0),
            Some((320.0, 320.0))
        );

        let text = MessageContent::Text {
            text: "plain text".to_string(),
            is_edited: false,
        };
        assert_eq!(
            compute_media_definite_widths(&text, None, false, true, 12.0, 520.0),
            None
        );
    }

    #[std::prelude::v1::test]
    fn hover_message_time_info_formats_localized_dates_delivery_and_fallbacks() {
        use chrono::TimeZone;

        let now_local = chrono::Local
            .with_ymd_and_hms(2026, 12, 7, 15, 30, 0)
            .single()
            .expect("valid local datetime");

        let make_msg = |direction: MessageDirection,
                        status: DeliveryStatus,
                        timestamp: &str,
                        is_edited: bool| MessageItemModel {
            id: 77,
            sender_id: 1,
            sender_name: "Me".to_string(),
            avatar_initials: "ME".to_string(),
            avatar_color: 0x0A84FF,
            direction,
            timestamp: timestamp.to_string(),
            delivery_status: status,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: "Hello".to_string(),
                is_edited,
            },
            bot_keyboard: None,
            is_pinned: false,
        };

        // 1. Today incoming with Unix seconds -> "今天 HH:MM" / "Today HH:MM"
        let today_dt = chrono::Local
            .with_ymd_and_hms(2026, 12, 7, 9, 5, 0)
            .single()
            .unwrap();
        let mut meta_today = MessageRichMeta::default();
        meta_today.timestamp_unix = today_dt.timestamp();
        let incoming = make_msg(MessageDirection::Incoming, DeliveryStatus::Read, "09:05", false);
        let zh_today =
            format_message_hover_time_info(&incoming, Some(&meta_today), false, now_local, "zh-CN");
        assert_eq!(zh_today.primary_time, "今天 09:05");
        assert_eq!(zh_today.secondary_meta, None);
        assert!(!zh_today.is_failed);
        let en_today =
            format_message_hover_time_info(&incoming, Some(&meta_today), false, now_local, "en");
        assert_eq!(en_today.primary_time, "Today 09:05");
        assert_eq!(en_today.secondary_meta, None);

        // 2. Yesterday outgoing with Unix milliseconds + Read + Edited clock
        let yesterday_dt = chrono::Local
            .with_ymd_and_hms(2026, 12, 6, 21, 30, 0)
            .single()
            .unwrap();
        let mut meta_yest = MessageRichMeta::default();
        meta_yest.timestamp_unix = yesterday_dt.timestamp_millis();
        meta_yest.edit_date = Some("21:35".to_string());
        let outgoing_read =
            make_msg(MessageDirection::Outgoing, DeliveryStatus::Read, "21:30", true);
        let zh_yest = format_message_hover_time_info(
            &outgoing_read,
            Some(&meta_yest),
            true,
            now_local,
            "zh-CN",
        );
        assert_eq!(zh_yest.primary_time, "昨天 21:30");
        assert_eq!(
            zh_yest.secondary_meta.as_deref(),
            Some("已读 · 已编辑 21:35")
        );
        let en_yest =
            format_message_hover_time_info(&outgoing_read, Some(&meta_yest), true, now_local, "en");
        assert_eq!(en_yest.primary_time, "Yesterday 21:30");
        assert_eq!(
            en_yest.secondary_meta.as_deref(),
            Some("Read · Edited 21:35")
        );

        // 3. Same-year earlier date + views count
        let same_yr_dt = chrono::Local
            .with_ymd_and_hms(2026, 11, 5, 14, 20, 0)
            .single()
            .unwrap();
        let mut meta_same_yr = MessageRichMeta::default();
        meta_same_yr.timestamp_unix = same_yr_dt.timestamp();
        meta_same_yr.views_count = Some(1500);
        let zh_same_yr = format_message_hover_time_info(
            &incoming,
            Some(&meta_same_yr),
            false,
            now_local,
            "zh-CN",
        );
        assert_eq!(zh_same_yr.primary_time, "11月5日 14:20");
        assert_eq!(zh_same_yr.secondary_meta.as_deref(), Some("1.5K 次浏览"));
        let en_same_yr = format_message_hover_time_info(
            &incoming,
            Some(&meta_same_yr),
            false,
            now_local,
            "en",
        );
        assert_eq!(en_same_yr.primary_time, "Nov 5, 14:20");
        assert_eq!(en_same_yr.secondary_meta.as_deref(), Some("1.5K views"));

        // 4. Previous year date
        let prev_yr_dt = chrono::Local
            .with_ymd_and_hms(2025, 3, 9, 8, 4, 0)
            .single()
            .unwrap();
        let mut meta_prev_yr = MessageRichMeta::default();
        meta_prev_yr.timestamp_unix = prev_yr_dt.timestamp();
        let zh_prev_yr = format_message_hover_time_info(
            &incoming,
            Some(&meta_prev_yr),
            false,
            now_local,
            "zh-CN",
        );
        assert_eq!(zh_prev_yr.primary_time, "2025/03/09 08:04");
        let en_prev_yr = format_message_hover_time_info(
            &incoming,
            Some(&meta_prev_yr),
            false,
            now_local,
            "en",
        );
        assert_eq!(en_prev_yr.primary_time, "2025-03-09 08:04");

        // 5. Fallback to msg.timestamp when meta is absent + Failed status flag
        let failed_out =
            make_msg(MessageDirection::Outgoing, DeliveryStatus::Failed, "09:18", false);
        let fallback_info =
            format_message_hover_time_info(&failed_out, None, true, now_local, "zh-CN");
        assert_eq!(fallback_info.primary_time, "09:18");
        assert_eq!(fallback_info.secondary_meta.as_deref(), Some("发送失败"));
        assert!(fallback_info.is_failed);
    }
}
