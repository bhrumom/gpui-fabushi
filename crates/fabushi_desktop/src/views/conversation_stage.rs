//! ConversationStage view component (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.4).
//!
//! Sub-components:
//! 1. Chat Header (Avatar, Title, Subtitle, Search, Call, Video Call, Drawer Toggle).
//! 2. Pinned Message Bar (Pinned snippet, jump to message).
//! 3. Virtualized Message Transcript with 11 canonical message cards:
//!    - TextMessageView
//!    - MediaMessageView
//!    - VoiceMessageView (5-bit waveform renderer)
//!    - AlbumMessageView
//!    - LocationMessageView
//!    - PollMessageView
//!    - ServiceMessageView
//!    - CallMessageView
//!    - StoryMessageView
//!    - InvoiceMessageView
//!    - InlineBotKeyboardView

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const STAGE_TOAST_BANNER_DURATION_MS: u64 = 2_000;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::avatar::ChannelAgentBrief;
use crate::components::tool_permission_dock::{
    PendingToolApproval, ToolApprovalDecision, ToolPermissionDock,
    render_tool_permission_dock_inline,
};
use crate::theme::{TdesktopThemePalette, solid_bubble_takes_dark_text, solid_bubble_text_rgb};
use crate::views::openbot::steps_and_trace::{
    AgentStepEntry, AgentStepKind, TRACE_HUE_BANDS, TraceModalAction, TraceSpanIcon, TraceSpanItem,
    TraceSpanKind, TraceWaterfallState, render_interactive_trace_waterfall_modal,
};
use crate::views::stage::activity_capsule::{
    ActivityCapsuleAction, ActivityCapsuleState, ActivityClockEntity,
};
pub use crate::views::stage::cards::*;
use crate::views::stage::history_drag_area::HistoryDragArea;
use crate::views::stage::history_view_highlight_manager::{
    ChatPaintHighlight, HistoryViewHighlightManager,
};
use crate::views::stage::openbot_stage_chrome::{
    OpenBotStageIcon, activity_str_to_openbot_mood, normalize_fabushi_plush_spec,
    openbot_stage_icon,
};
use crate::views::stage::pinned_bar::PinnedTracker;
use crate::views::stage::rich_meta::MessageRichMeta;
use crate::views::stage::selectable_text::{
    MeasuredTextRun, MessageTextCursor, MessageTextSelection, PendingRichTextClick,
    RichTextSelectionContext, SelectableTextMouseDown, TextSelectionDragObserver,
    hit_test_message_runs, word_range_at,
};
use crate::views::stage::session_hud::{
    AgentMode, ExecutionLocationHudState, SessionHudAction, SessionHudState,
    render_execution_location_popover,
};
use crate::views::stage::stage_bars::{
    ChatSearchBarLayout, MUSE_STAGE_BOT_HEADER_HEIGHT_PX,
    MUSE_STAGE_TOP_CHROME_BOT_SCRIM_HEIGHT_PX, MUSE_STAGE_TOP_CHROME_PEER_SCRIM_HEIGHT_PX,
    MuseStageHeaderProps, OpenBotHeaderProps, OpenBotModelPickerPopoverProps, TopBarUiAction,
    compute_chat_search_bar_layout, compute_muse_top_chrome_popover_top_y,
    render_muse_apple_stage_header, render_muse_stage_top_fade_scrim,
    render_openbot_conversation_header, render_openbot_model_picker_popover,
    render_openbot_pinned_messages_popover, render_pinned_banner_46px, render_scroll_to_bottom_fab,
    render_side_chats_popover, render_stage_more_menu_overlay, render_stage_search_bar,
    render_stage_top_bar_with_group_ext, resolve_muse_side_chats_popover_top_y,
};
use crate::views::stage::stage_bubble::{
    BotAssistRenderContext, BubbleGroupLayout, OpenBotBubbleExtra, render_message_row_openbot,
    render_openbot_agent_step_list,
};
use crate::views::stage::stage_context_menu::ReactionOverlayMode;
use crate::views::stage::wallpaper::{
    render_empty_history_placeholder, render_empty_no_chat_pill, render_guest_welcome_stage,
    render_loading_history_skeleton, render_openbot_agent_empty_state,
    render_openbot_channel_empty_state, render_openbot_stage_backdrop,
    render_syncing_workspace_placeholder, render_themed_wallpaper,
    resolve_openbot_stage_backdrop_hex,
};
use opencode_core::{
    FollowEffect, FollowEvent, FollowMachine, FollowState, JUMP_TO_LATEST_THRESHOLD_SCREENS,
    LineReveal, LineRevealConfig, LiveActivity, RunEvent, RunSignals, SessionRunState,
    snap_stream_slice,
};

pub use crate::views::stage::cards::text_card::{
    BUBBLE_RADIUS_LARGE, BUBBLE_RADIUS_SMALL, BubbleRounding,
    K_ATTACH_MESSAGE_TO_PREVIOUS_SECONDS_DELTA, MSG_MAX_WIDTH, MSG_MIN_WIDTH, RichSpanKind,
    RichTextSpan, parse_markdown_spans, render_bubble_tail,
};

/// Narrow viewport breakpoint (`768px`) across which reading anchors are preserved verbatim.
pub const NARROW_VIEWPORT_BREAKPOINT_PX: f32 = 768.0;

/// Exact reading anchor preserved across narrow `<768px` resizes and disclosure toggles.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingAnchor {
    pub session_id: String,
    pub anchor_key: String,
    pub scroll_y: f32,
}

pub fn parse_timestamp_seconds(ts: &str) -> Option<i64> {
    let ts = ts.trim();
    if let Ok(secs) = ts.parse::<i64>() {
        return Some(secs);
    }
    let parts: Vec<&str> = ts.split(':').collect();
    if parts.len() == 2 {
        if let (Ok(h), Ok(m)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
            return Some(h * 3600 + m * 60);
        }
    } else if parts.len() == 3 {
        if let (Ok(h), Ok(m), Ok(s)) = (
            parts[0].parse::<i64>(),
            parts[1].parse::<i64>(),
            parts[2].parse::<i64>(),
        ) {
            return Some(h * 3600 + m * 60 + s);
        }
    }
    None
}

/// Compute consecutive message attachment flags (attached_prev, attached_next)
/// based on identical sender, message direction, and 900-second threshold.
pub fn compute_attachment(messages: &[MessageItemModel], index: usize) -> (bool, bool) {
    if index >= messages.len() {
        return (false, false);
    }
    let current = &messages[index];
    if matches!(
        current.content,
        MessageContent::Service { .. } | MessageContent::ContextCompactionMarker(_)
    ) {
        return (false, false);
    }

    let attached_prev = if index > 0 {
        let prev = &messages[index - 1];
        if matches!(
            prev.content,
            MessageContent::Service { .. } | MessageContent::ContextCompactionMarker(_)
        ) {
            false
        } else if prev.sender_id == current.sender_id && prev.direction == current.direction {
            let prev_sec = parse_timestamp_seconds(&prev.timestamp);
            let cur_sec = parse_timestamp_seconds(&current.timestamp);
            match (prev_sec, cur_sec) {
                (Some(p), Some(c)) => (c - p).abs() <= K_ATTACH_MESSAGE_TO_PREVIOUS_SECONDS_DELTA,
                _ => true,
            }
        } else {
            false
        }
    } else {
        false
    };

    let attached_next = if index + 1 < messages.len() {
        let next = &messages[index + 1];
        if matches!(
            next.content,
            MessageContent::Service { .. } | MessageContent::ContextCompactionMarker(_)
        ) {
            false
        } else if next.sender_id == current.sender_id && next.direction == current.direction {
            let next_sec = parse_timestamp_seconds(&next.timestamp);
            let cur_sec = parse_timestamp_seconds(&current.timestamp);
            match (next_sec, cur_sec) {
                (Some(n), Some(c)) => (n - c).abs() <= K_ATTACH_MESSAGE_TO_PREVIOUS_SECONDS_DELTA,
                _ => true,
            }
        } else {
            false
        }
    } else {
        false
    };

    (attached_prev, attached_next)
}

#[derive(Debug, Clone)]
pub struct RowHeightCache {
    pub measured_heights: std::collections::HashMap<u64, f32>,
    /// Per-row current height (0-indexed, length == M) stored in `f64` to prevent cancellation drift.
    row_heights: Vec<f64>,
    /// 1-indexed Fenwick tree (Binary Indexed Tree) supporting O(log M) point updates,
    /// O(log M) prefix-sum queries, and O(log M) binary-lifted lower-bound lookup.
    fenwick_tree: Vec<f64>,
    /// Message ID -> row index synchronized with `rebuild_prefix_sums` for O(log M) single-row updates.
    id_to_index: std::collections::HashMap<u64, usize>,
    pub total_height: f32,
    pub dirty: bool,
}

impl RowHeightCache {
    pub fn new() -> Self {
        Self {
            measured_heights: std::collections::HashMap::new(),
            row_heights: Vec::new(),
            fenwick_tree: Vec::new(),
            id_to_index: std::collections::HashMap::new(),
            total_height: 0.0,
            dirty: true,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn len(&self) -> usize {
        self.row_heights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.row_heights.is_empty()
    }

    pub fn estimate_row_height(msg: &MessageItemModel, attached_prev: bool) -> f32 {
        let margin = if attached_prev { 2.0 } else { 8.0 };
        let estimated = match &msg.content {
            MessageContent::Service { .. } => 32.0,
            MessageContent::Text { text, .. } => {
                let lines: usize = text
                    .split('\n')
                    .map(|line| {
                        let cols: usize = line
                            .chars()
                            .map(|c| if (c as u32) > 0x2E7F { 2 } else { 1 })
                            .sum();
                        cols.max(1).div_ceil(42)
                    })
                    .sum();
                let lines = lines.max(1) as f32;
                let reply_h = if msg.reply_to.is_some() { 28.0 } else { 0.0 };
                let reaction_h = if !msg.reactions.is_empty() { 24.0 } else { 0.0 };
                let bot_kb_h = msg.bot_keyboard.as_ref().map_or(0.0, |rows| {
                    if rows.is_empty() {
                        0.0
                    } else {
                        (rows.len() as f32) * 38.0 + 4.0
                    }
                });
                (26.0 + reply_h + (lines * 20.0) + reaction_h + bot_kb_h + margin)
                    .clamp(42.0, 600.0)
            }
            MessageContent::Media { caption, .. } => {
                let caption_lines = caption.as_ref().map_or(0, |c| c.split('\n').count()) as f32;
                (240.0 + caption_lines * 18.0 + margin).min(600.0)
            }
            MessageContent::Voice { transcript, .. } => {
                let extra = transcript
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|t| {
                        let chars = t.chars().count();
                        let wrapped_lines = ((chars + 23) / 24).max(1).min(8) as f32;
                        12.0 + wrapped_lines * 18.0
                    })
                    .unwrap_or(0.0);
                56.0 + extra + margin
            }
            MessageContent::VideoNote { diameter, .. } => {
                (*diameter as f32).clamp(180.0, 260.0) + margin
            }
            MessageContent::Album { .. } => 260.0 + margin,
            MessageContent::Location { .. } => 180.0 + margin,
            MessageContent::Poll { options, .. } => {
                (52.0 + (options.len() as f32 * 34.0) + 36.0 + margin).min(600.0)
            }
            MessageContent::Call { .. } => 60.0 + margin,
            MessageContent::Story { .. } => 220.0 + margin,
            MessageContent::Invoice { .. } => 240.0 + margin,
            MessageContent::BotKeyboard { .. } => 60.0 + margin,
            MessageContent::GenerativeCard(card) => {
                (64.0 + (card.components.len() as f32 * 28.0) + margin).clamp(64.0, 600.0)
            }
            MessageContent::LocalBotAssistCard(card) => {
                use bot_browser::{AssistCardPayload, AssistCardStatus};
                let h = if let Some(ref sc) = card.subagent_card {
                    match sc {
                        BotAssistCard::BrowserSubagentActivity(act) => {
                            if !act.expanded {
                                60.0
                            } else {
                                let step_h = (act.steps.len().max(1) as f32 * 22.0).min(180.0);
                                let shot_h = if act.latest_screenshot_png.is_empty() {
                                    0.0
                                } else {
                                    168.0
                                };
                                let dl_h = if act.downloads.is_empty() {
                                    0.0
                                } else {
                                    40.0 + (act.downloads.len() as f32 * 38.0).min(160.0)
                                };
                                (120.0 + step_h + shot_h + dl_h).clamp(160.0, 560.0)
                            }
                        }
                        BotAssistCard::BrowserDomainApproval(apr) => match apr.status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => {
                                if apr.display_warning.is_some() {
                                    270.0
                                } else {
                                    218.0
                                }
                            }
                            _ => 118.0,
                        },
                        BotAssistCard::MiniAppReviewAuth(card) => card.estimated_height(),
                    }
                } else {
                    match &card.payload {
                        AssistCardPayload::VaultLogin { status, .. } => match status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => 340.0,
                            _ => 112.0,
                        },
                        AssistCardPayload::ReuseConfirm { status, .. } => match status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => 210.0,
                            _ => 112.0,
                        },
                        AssistCardPayload::QrLogin { status, .. } => match status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => 336.0,
                            _ => 152.0,
                        },
                        AssistCardPayload::ClickCaptcha {
                            status,
                            element_rect,
                            ..
                        } => match status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => {
                                let (_, disp_h) = compute_captcha_display_size(element_rect);
                                disp_h + 150.0
                            }
                            _ => 112.0,
                        },
                        AssistCardPayload::BrowserLivePreview { .. } => 352.0,
                        AssistCardPayload::ConnectorAction { status, .. } => match status {
                            AssistCardStatus::AwaitingUser
                            | AssistCardStatus::TimedOutResumable => 196.0,
                            _ => 112.0,
                        },
                    }
                };
                h + margin
            }
            MessageContent::AgentPlanCard(plan) => {
                if plan.collapsed || plan.steps.is_empty() {
                    54.0 + margin
                } else {
                    (52.0 + (plan.steps.len() as f32 * 26.0) + margin).clamp(64.0, 420.0)
                }
            }
            MessageContent::ContextCompactionMarker(_) => 44.0 + margin,
            MessageContent::Document { caption, .. } => {
                let cap_h = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| {
                        let lines = c.split('\n').map(|l| (l.chars().count() / 36).max(1)).sum::<usize>().max(1);
                        (lines as f32) * 20.0 + 8.0
                    })
                    .unwrap_or(0.0);
                (72.0 + cap_h + margin).min(600.0)
            }
            MessageContent::Audio { caption, .. } => {
                let cap_h = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| {
                        let lines = c.split('\n').map(|l| (l.chars().count() / 36).max(1)).sum::<usize>().max(1);
                        (lines as f32) * 20.0 + 8.0
                    })
                    .unwrap_or(0.0);
                (72.0 + cap_h + margin).min(600.0)
            }
            MessageContent::Sticker { height, .. } => (*height as f32).clamp(112.0, 200.0) + margin,
            MessageContent::Animation { caption, .. } => {
                let cap_h = caption.as_ref().map_or(0.0, |_| 22.0);
                210.0 + cap_h + margin
            }
            MessageContent::Contact { .. } => 76.0 + margin,
            MessageContent::LiveLocation { .. } => 176.0 + margin,
            MessageContent::Venue { .. } => 172.0 + margin,
            MessageContent::WebPage { .. } => 148.0 + margin,
            MessageContent::Dice { .. } => 112.0 + margin,
            MessageContent::Todo(todo) => {
                (76.0 + (todo.items.len() as f32 * 34.0) + 32.0 + margin).clamp(96.0, 560.0)
            }
            MessageContent::HtmlWidget { height, .. } => {
                (height.unwrap_or(120) as f32).clamp(88.0, 320.0) + margin
            }
        };
        estimated.clamp(24.0, 600.0)
    }

    /// Linear-time O(M) Fenwick tree build over `messages`.
    pub fn rebuild_prefix_sums(&mut self, messages: &[MessageItemModel]) {
        let n = messages.len();
        self.row_heights.clear();
        self.row_heights.reserve(n);
        self.fenwick_tree.clear();
        self.fenwick_tree.resize(n + 1, 0.0);
        self.id_to_index.clear();
        self.id_to_index.reserve(n);

        let mut total = 0.0_f64;
        for (idx, msg) in messages.iter().enumerate() {
            let h = match self.measured_heights.get(&msg.id) {
                Some(&measured) => measured,
                None => {
                    let attached_prev = compute_attachment(messages, idx).0;
                    Self::estimate_row_height(msg, attached_prev)
                }
            };
            let h_f64 = if h.is_finite() && h >= 0.0 {
                h as f64
            } else {
                0.0
            };
            self.row_heights.push(h_f64);
            self.id_to_index.insert(msg.id, idx);
            total += h_f64;

            let bit_idx = idx + 1;
            self.fenwick_tree[bit_idx] += h_f64;
            let parent = bit_idx + (bit_idx & bit_idx.wrapping_neg());
            if parent <= n {
                self.fenwick_tree[parent] += self.fenwick_tree[bit_idx];
            }
        }
        self.total_height = total as f32;
        self.dirty = false;
    }

    #[inline]
    fn prefix_sum_f64(&self, inclusive_idx: usize) -> f64 {
        let n = self.row_heights.len();
        if n == 0 {
            return 0.0;
        }
        let mut i = (inclusive_idx + 1).min(n);
        let mut sum = 0.0_f64;
        while i > 0 {
            sum += self.fenwick_tree[i];
            i -= i & i.wrapping_neg();
        }
        sum
    }

    /// Returns the cumulative bottom Y offset of row `inclusive_idx` (sum of heights `0..=inclusive_idx`)
    /// in O(log M), or `None` if `inclusive_idx >= self.len()`.
    pub fn prefix_sum(&self, inclusive_idx: usize) -> Option<f32> {
        if inclusive_idx >= self.row_heights.len() {
            return None;
        }
        Some(self.prefix_sum_f64(inclusive_idx) as f32)
    }

    /// Returns the top Y offset of row `idx` (sum of heights `0..idx`) in O(log M).
    pub fn row_top_offset(&self, idx: usize) -> f32 {
        if idx == 0 || self.row_heights.is_empty() {
            0.0
        } else {
            self.prefix_sum_f64(idx - 1) as f32
        }
    }

    /// O(log M) Fenwick tree point update for row `idx`.
    pub fn update_row_height_at(&mut self, idx: usize, new_height: f32) -> bool {
        let n = self.row_heights.len();
        if idx >= n {
            return false;
        }
        let clamped = if new_height.is_finite() && new_height >= 0.0 {
            new_height as f64
        } else {
            0.0
        };
        let old = self.row_heights[idx];
        let delta = clamped - old;
        if delta == 0.0 {
            return false;
        }
        self.row_heights[idx] = clamped;
        let mut i = idx + 1;
        while i <= n {
            self.fenwick_tree[i] += delta;
            i += i & i.wrapping_neg();
        }
        self.total_height = self.prefix_sum_f64(n - 1).max(0.0) as f32;
        true
    }

    /// Records a layout-measured row height for `msg_id` and updates the Fenwick tree in O(log M)
    /// without marking the full cache dirty when `msg_id` is already indexed.
    pub fn update_measured_height(&mut self, msg_id: u64, measured_h: f32) -> bool {
        if !measured_h.is_finite() || measured_h <= 1.0 {
            return false;
        }
        let needs_update = self
            .measured_heights
            .get(&msg_id)
            .is_none_or(|&prev| (prev - measured_h).abs() > 0.5);
        if !needs_update {
            return false;
        }
        self.measured_heights.insert(msg_id, measured_h);
        if !self.dirty {
            if let Some(&idx) = self.id_to_index.get(&msg_id) {
                self.update_row_height_at(idx, measured_h);
                return true;
            }
            self.mark_dirty();
        }
        true
    }

    /// O(log M) point update when a single message at `idx` changed content/collapse state.
    /// Falls back to full rebuild only if the cache is dirty or length no longer matches.
    pub fn update_row_height_for_index(&mut self, messages: &[MessageItemModel], idx: usize) {
        if self.dirty || self.row_heights.len() != messages.len() || idx >= messages.len() {
            self.rebuild_prefix_sums(messages);
            return;
        }
        let msg = &messages[idx];
        self.measured_heights.remove(&msg.id);
        let attached_prev = compute_attachment(messages, idx).0;
        let h = Self::estimate_row_height(msg, attached_prev);
        self.id_to_index.insert(msg.id, idx);
        self.update_row_height_at(idx, h);
    }

    /// O(log M) amortized append of a new row at the tail of the Fenwick tree.
    pub fn push_row(&mut self, msg_id: u64, height: f32) {
        let h_f64 = if height.is_finite() && height >= 0.0 {
            height as f64
        } else {
            0.0
        };
        let idx = self.row_heights.len();
        let new_len = idx + 1;
        self.row_heights.push(h_f64);
        self.id_to_index.insert(msg_id, idx);
        if self.fenwick_tree.is_empty() {
            self.fenwick_tree.push(0.0);
        }
        let lowbit = new_len & new_len.wrapping_neg();
        let mut bucket_sum = h_f64;
        let mut k = 1usize;
        while k < lowbit {
            bucket_sum += self.fenwick_tree[new_len - k];
            k <<= 1;
        }
        self.fenwick_tree.push(bucket_sum);
        self.total_height = self.prefix_sum_f64(idx).max(0.0) as f32;
    }

    /// O(log M) Fenwick update when only the tail message changed (e.g., live bot streaming).
    /// Falls back to a full rebuild if the cache is dirty or its length no longer matches.
    pub fn update_last_row_height(&mut self, messages: &[MessageItemModel]) {
        if messages.is_empty() {
            self.row_heights.clear();
            self.fenwick_tree.clear();
            self.id_to_index.clear();
            self.total_height = 0.0;
            self.dirty = false;
            return;
        }
        let last_idx = messages.len() - 1;
        self.update_row_height_for_index(messages, last_idx);
    }

    /// O(log M) binary-lifted lower-bound lookup returning the smallest 0-based row index `i`
    /// such that `prefix_sum(i) >= target_y`, clamped to `total_items - 1`.
    pub fn lower_bound(&self, target_y: f32, total_items: usize) -> usize {
        let n = self.row_heights.len().min(total_items);
        if n == 0 || !target_y.is_finite() || target_y <= 0.0 {
            return 0;
        }
        let target = target_y as f64;
        let mut pos = 0usize;
        let mut accum = 0.0_f64;
        let mut bit = 1usize << (usize::BITS - 1 - n.leading_zeros());
        while bit > 0 {
            let next = pos + bit;
            if next <= n && accum + self.fenwick_tree[next] < target {
                accum += self.fenwick_tree[next];
                pos = next;
            }
            bit >>= 1;
        }
        pos.min(total_items.saturating_sub(1))
    }

    pub fn visible_range(
        &self,
        scroll_top: f32,
        viewport_height: f32,
        overscan_px: f32,
        total_items: usize,
    ) -> (usize, usize) {
        if total_items == 0 || self.row_heights.is_empty() {
            return (0, 0);
        }
        let top_bound = (scroll_top - overscan_px).max(0.0);
        let bottom_bound = scroll_top + viewport_height + overscan_px;

        let start_idx = self.lower_bound(top_bound, total_items);
        let end_idx = self.lower_bound(bottom_bound, total_items);

        (
            start_idx,
            end_idx.max(start_idx).min(total_items.saturating_sub(1)),
        )
    }
}

impl Default for RowHeightCache {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageContextMenuState {
    pub message_id: u64,
    pub position: Point<Pixels>,
    pub is_outgoing: bool,
    pub is_pinned: bool,
    pub text_snippet: Option<String>,
    pub link_url: Option<String>,
    pub is_local_only: bool,
}

pub const DEFAULT_ROOM_AGENT_STALE_AFTER_MS: u64 = 25_000;

/// Live multi-agent floor control, handoff trail, and shared workspace state for a group chat.
/// Automatically expires when `now_ms - updated_at_ms > stale_after_ms` so crashed turns never
/// leave stuck activity indicators in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomAgentLiveState {
    pub current_speaker: Option<String>,
    pub queued_count: usize,
    pub loop_hops: u32,
    pub last_handoff: Option<(String, String, u32, u32)>,
    pub updated_at_ms: i64,
    pub stale_after_ms: u64,
    pub workspace_revision: u64,
    pub last_workspace_key: Option<String>,
}

impl Default for RoomAgentLiveState {
    fn default() -> Self {
        Self {
            current_speaker: None,
            queued_count: 0,
            loop_hops: 0,
            last_handoff: None,
            updated_at_ms: 0,
            stale_after_ms: DEFAULT_ROOM_AGENT_STALE_AFTER_MS,
            workspace_revision: 0,
            last_workspace_key: None,
        }
    }
}

impl RoomAgentLiveState {
    pub fn is_expired(&self, now_ms: i64) -> bool {
        if self.updated_at_ms <= 0 {
            return true;
        }
        now_ms.saturating_sub(self.updated_at_ms) > self.stale_after_ms as i64
    }

    pub fn is_active(&self, now_ms: i64) -> bool {
        !self.is_expired(now_ms)
            && (self.current_speaker.is_some()
                || self.queued_count > 0
                || self.last_handoff.is_some()
                || self.last_workspace_key.is_some())
    }

    pub fn apply_floor_changed(
        &mut self,
        current_speaker: Option<String>,
        queued_count: usize,
        loop_hops: u32,
        now_ms: i64,
    ) {
        let cleaned = current_speaker.filter(|s| !s.trim().is_empty());
        self.current_speaker = cleaned;
        self.queued_count = queued_count;
        self.loop_hops = loop_hops;
        if self.current_speaker.is_none() && self.queued_count == 0 {
            self.last_handoff = None;
        }
        self.updated_at_ms = now_ms;
    }

    pub fn apply_handoff(
        &mut self,
        from_agent: String,
        to_agent: String,
        hop: u32,
        max_hops: u32,
        now_ms: i64,
    ) {
        self.loop_hops = hop;
        self.last_handoff = Some((from_agent, to_agent.clone(), hop, max_hops));
        if self.current_speaker.is_none() && !to_agent.trim().is_empty() {
            self.current_speaker = Some(to_agent);
        }
        self.updated_at_ms = now_ms;
    }

    pub fn apply_workspace_updated(&mut self, revision: u64, key: String, now_ms: i64) {
        self.workspace_revision = revision;
        self.last_workspace_key = (!key.trim().is_empty()).then_some(key);
        self.updated_at_ms = now_ms;
    }

    pub fn format_handoff_trail(&self, lang_id: &str) -> Option<String> {
        let (from, to, hop, max_hops) = self.last_handoff.as_ref()?;
        if lang_id.starts_with("zh") {
            Some(format!("{from} → {to} · 第 {hop}/{max_hops} 轮"))
        } else {
            Some(format!("{from} → {to} · Turn {hop}/{max_hops}"))
        }
    }
}

/// Mutually-exclusive thinking indicator mode for `ConversationStage` so the transcript never
/// renders both `stage-sand-activity-line` and `stage-bot-thinking-indicator` simultaneously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageThinkingPresentation {
    None,
    /// Multi-agent room floor indicator (`stage-sand-activity-line`), merged with active bot detail.
    RoomFloor,
    /// Single-bot thinking indicator (`stage-bot-thinking-indicator`) with plush avatar & live steps.
    BotActivity,
}

/// Interactive stage-level intents emitted by `ConversationStage` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageAction {
    OpenSenderDm {
        user_id: u64,
        sender_name: String,
    },
    DecideToolApproval {
        approval_id: String,
        decision: ToolApprovalDecision,
    },
    ToggleBotCompanion,
    // Additive M3 OpenBot ConversationHeader intents (UI-F09)
    OpenAssistantSettings,
    OpenChannelSettings,
    OpenContactProfile,
    ToggleSidePanel,
    NewThread,
    SelectThread(Option<String>),
    DeleteThread {
        thread_id: String,
        label: String,
    },
    SelectModel {
        provider_id: Option<String>,
        model_id: Option<String>,
        thinking_level: Option<String>,
    },
    OpenAiProvidersSettings,
    InspectAiProviderSettings(String),
    RefreshModelCatalog,
    ReauthenticateAiProvider {
        provider_id: String,
        kind_hint: Option<String>,
    },
    CancelAiProviderReauth,
    RefreshAndActivateAiProvider(String),
    RefreshAllAiProviders,
    ToggleProfilePopover(bool),
    InspectGroupMember {
        user_id: u64,
    },
    CompactActiveContext,
    StartFreshBotChat,
    // M4 Forum Topics & Linked Channel Discussion Comments (TD-F18, TD-F19)
    ClearActiveTopic,
    OpenEditActiveTopic,
    OpenPostComments {
        channel_chat_id: u64,
        post_message_id: u64,
    },
    ClosePostComments,
    OpenLinkedDiscussionGroup(u64),
}

#[derive(Debug, Clone)]
pub struct ActiveCommentsThread {
    pub channel_chat_id: u64,
    pub channel_title: String,
    pub post_message_id: u64,
    pub post_preview: String,
    pub discussion_chat_id: u64,
    pub discussion_message_id: u64,
    pub comments: Vec<MessageItemModel>,
    pub is_loading: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InChatDateFilter {
    #[default]
    Any,
    Today,
    Last7Days,
    Last30Days,
}

impl InChatDateFilter {
    pub fn next(self) -> Self {
        match self {
            Self::Any => Self::Today,
            Self::Today => Self::Last7Days,
            Self::Last7Days => Self::Last30Days,
            Self::Last30Days => Self::Any,
        }
    }

    pub fn label(self, is_zh: bool) -> &'static str {
        match self {
            Self::Any => "",
            Self::Today => {
                if is_zh {
                    "今天"
                } else {
                    "Today"
                }
            }
            Self::Last7Days => {
                if is_zh {
                    "近7天"
                } else {
                    "7d"
                }
            }
            Self::Last30Days => {
                if is_zh {
                    "近30天"
                } else {
                    "30d"
                }
            }
        }
    }

    pub fn from_timestamp_ms(self, now_ms: i64) -> Option<i64> {
        match self {
            Self::Any => None,
            Self::Today => Some(now_ms.saturating_sub(86_400_000)),
            Self::Last7Days => Some(now_ms.saturating_sub(7 * 86_400_000)),
            Self::Last30Days => Some(now_ms.saturating_sub(30 * 86_400_000)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InChatSearchRequest {
    pub seq: u64,
    pub chat_id: u64,
    pub query: String,
    pub sender_id: Option<u64>,
    pub from_date: Option<i64>,
    pub to_date: Option<i64>,
    pub media_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedBannerEntry {
    pub msg_id: u64,
    pub preview_text: String,
    pub sender_name: String,
    pub thumb_url: Option<String>,
}

pub const AGENT_ACTIVITY_AVATAR_PX: f32 = 32.0;
pub const AGENT_ACTIVITY_STEPS_MAX_HEIGHT_PX: f32 = 220.0;
pub const AGENT_ACTIVITY_ELAPSED_AFTER_SECS: u64 = 5;
pub const AGENT_ACTIVITY_PLAIN_ELAPSED_AFTER_SECS: u64 = 60;
pub const SCROLL_RAIL_TICK_HEIGHT_PX: f32 = 2.0;
pub const SCROLL_RAIL_WAVE_WIDTHS_PX: [f32; 5] = [4.0, 8.0, 10.0, 12.0, 16.0];
pub const DIRECT_DM_STREAM_WIDTH_PX: f32 = 760.0;
pub const DIRECT_DM_ONLINE_DOT_PX: f32 = 5.0;
pub const DIRECT_DM_TYPING_IDLE_TIMEOUT_MS: u64 = 3_000;

/// Single-source-of-truth layout snapshot for OpenBot's bubble-less `AgentActivity` thinking row (`UI-F10-02`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentActivityLayoutSnapshot {
    pub visible: bool,
    pub bubble_less: bool,
    pub avatar_px: f32,
    pub shimmer_active: bool,
    pub shimmer_frozen_reduced_motion: bool,
    pub steps_max_height_px: f32,
    pub elapsed_visible: bool,
}

pub fn compute_agent_activity_layout(
    active: bool,
    elapsed_secs: u64,
    plain_mode: bool,
    reduced_motion: bool,
) -> AgentActivityLayoutSnapshot {
    let threshold = if plain_mode {
        AGENT_ACTIVITY_PLAIN_ELAPSED_AFTER_SECS
    } else {
        AGENT_ACTIVITY_ELAPSED_AFTER_SECS
    };
    AgentActivityLayoutSnapshot {
        visible: active,
        bubble_less: true,
        avatar_px: AGENT_ACTIVITY_AVATAR_PX,
        shimmer_active: active && !reduced_motion,
        shimmer_frozen_reduced_motion: active && reduced_motion,
        steps_max_height_px: AGENT_ACTIVITY_STEPS_MAX_HEIGHT_PX,
        elapsed_visible: active && elapsed_secs >= threshold,
    }
}

/// Single-source-of-truth layout snapshot for `ChatScrollRail` minimap wave ticks (`UI-F10-05`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollRailLayoutSnapshot {
    pub visible: bool,
    pub tick_px: f32,
    pub wave_widths_px: [f32; 5],
}

pub fn compute_scroll_rail_layout(msg_count: usize, turn_count: usize) -> ScrollRailLayoutSnapshot {
    ScrollRailLayoutSnapshot {
        visible: msg_count >= 3 && turn_count >= 2,
        tick_px: SCROLL_RAIL_TICK_HEIGHT_PX,
        wave_widths_px: SCROLL_RAIL_WAVE_WIDTHS_PX,
    }
}

/// Live `DirectConversation` human 1:1 DM typing/presence controller (`DirectConversation.tsx:L175`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DirectDmState {
    pub peer_online: bool,
    pub typing_active: bool,
    pub last_typing_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectDmSnapshot {
    pub stream_width_px: f32,
    pub online_dot_px: f32,
    pub typing_active: bool,
    pub typing_idle_timeout_ms: u64,
    pub send_disabled: bool,
}

impl DirectDmState {
    pub fn on_text_input(&mut self, value: &str, now_ms: u64) {
        if value.trim().is_empty() {
            self.typing_active = false;
            self.last_typing_ms = None;
        } else {
            self.typing_active = true;
            self.last_typing_ms = Some(now_ms);
        }
    }

    pub fn tick(&mut self, now_ms: u64) {
        if let Some(last) = self.last_typing_ms {
            if now_ms.saturating_sub(last) >= DIRECT_DM_TYPING_IDLE_TIMEOUT_MS {
                self.typing_active = false;
            }
        }
    }

    pub fn send_disabled(&self, draft: &str) -> bool {
        draft.trim().is_empty()
    }

    pub fn snapshot(&self, draft: &str) -> DirectDmSnapshot {
        DirectDmSnapshot {
            stream_width_px: DIRECT_DM_STREAM_WIDTH_PX,
            online_dot_px: DIRECT_DM_ONLINE_DOT_PX,
            typing_active: self.typing_active,
            typing_idle_timeout_ms: DIRECT_DM_TYPING_IDLE_TIMEOUT_MS,
            send_disabled: self.send_disabled(draft),
        }
    }
}

pub struct ConversationStage {
    pub active_chat_id: Option<u64>,
    pub chat_title: String,
    pub chat_subtitle: String,
    pub chat_avatar_initials: String,
    pub chat_avatar_color: u32,
    pub chat_avatar_url: Option<String>,
    pub pinned_message: Option<String>,
    pub messages: Vec<MessageItemModel>,
    pub is_inspector_open: bool,
    pub is_bot_companion_open: bool,
    pub pending_call_request: bool,
    pub pending_video_call: bool,
    pub pending_media_url: Option<(String, bool)>,
    pub pending_open_url: Option<String>,
    pub pending_open_url_external: bool,
    pub pending_open_url_force_builtin: bool,
    pub pending_open_html_widget: Option<(u64, String, Option<u64>)>,
    pub pending_media_viewer: Option<(Vec<(String, bool, Option<String>)>, usize)>,
    pub pending_media_viewer_items:
        Option<(Vec<crate::views::media_viewer::MediaViewerItem>, usize)>,
    pub pending_iv_url: Option<(String, String)>,
    pub pending_bot_action: Option<String>,
    pub pending_bot_action_msg_id: Option<u64>,
    pub pending_bot_button_action: Option<(u64, InlineButtonType)>,
    pub pending_callback_buttons: std::collections::HashSet<(u64, String)>,
    pub streaming_bot_draft: Option<(u64, String)>,
    pub streaming_bot_drafts_by_chat: std::collections::HashMap<u64, (u64, String)>,
    pub pending_edit_message: Option<(u64, String)>,
    pub pending_forward_message_ids: Option<Vec<u64>>,
    pub pending_delete_message_ids: Option<Vec<u64>>,
    pub pending_pin_toggle: Option<(u64, bool)>,
    pub pending_translate_message_id: Option<u64>,
    pub pending_poll_vote: Option<(u64, u32)>,
    pub pending_reaction_toggle: Option<(u64, String)>,
    pub pending_reaction_actions: VecDeque<(u64, String, bool)>,
    pub pending_voice_playback: Option<(u64, bool, f32, f32)>,
    pub pending_video_note_playback: Option<(u64, bool, bool)>,
    pub pending_download_url: Option<(String, String)>,
    pub pending_dropped_paths: Option<Vec<PathBuf>>,
    pub pending_open_profile_peer_id: Option<u64>,
    pub pending_clear_history: bool,
    pub pending_export_chat: bool,
    pub pending_toggle_mute: bool,
    pub pending_change_wallpaper: bool,
    pub pending_toggle_pin_chat: bool,
    pub pending_set_ttl_seconds: Option<u32>,
    pub pending_toggle_block_peer: bool,
    pub pending_delete_or_leave_chat: bool,
    pub is_muted_chat: bool,
    pub is_pinned_chat: bool,
    pub is_peer_blocked: bool,
    pub is_group_chat: bool,
    pub is_saved_messages: bool,
    pub message_ttl_seconds: u32,
    pub ttl_submenu_open: bool,
    pub chat_histories: std::collections::HashMap<u64, Vec<MessageItemModel>>,
    /// Chronological anchor metadata for strictly-local timeline messages (error cards,
    /// browser takeover / QR / captcha / vault / connector assist cards, plan cards,
    /// compaction markers, local dividers): `local_msg_id -> (anchor_remote_msg_id, created_at_ms)`.
    pub local_message_anchors: std::collections::HashMap<u64, (u64, i64)>,
    /// Client-nonce IDs of in-flight local Fabushi bot messages (streaming or finalized locally,
    /// not yet promoted to an authoritative server `message_id`). Preserved alongside
    /// `DeliveryStatus::Sending` outgoing drafts during history reconciliation so mid-turn
    /// history fetches never drop or reorder them relative to pending user messages.
    pub pending_local_bot_nonces: std::collections::HashSet<u64>,
    /// `BrowserLivePreview` card IDs hydrated from SQLite from a previous app session.
    /// Kept visually intact, but never reused/overwritten by new live browser sessions
    /// that happen to share the deterministic `local_chat_{chat}_bot_{bot}` `session_id`.
    pub hydrated_stale_browser_card_ids: std::collections::HashSet<String>,
    pub chat_pinned_messages: std::collections::HashMap<u64, Option<String>>,
    pub chat_pinned_entries: std::collections::HashMap<u64, Vec<PinnedBannerEntry>>,
    pub message_expirations: std::collections::HashMap<u64, i64>,
    pub scroll_handle: ScrollHandle,
    pub row_height_cache: RowHeightCache,
    pub is_anchored_to_bottom: bool,
    pub chat_scroll_positions: std::collections::HashMap<u64, (Point<Pixels>, bool)>,
    pub unread_incoming_count: usize,
    pub unread_anchor_msg_id: Option<u64>,
    pub active_context_menu: Option<MessageContextMenuState>,
    pub context_menu_reactions_expanded: bool,
    pub pending_reply: Option<ReplyReference>,
    pub simulated_max_offset: Option<Size<Pixels>>,
    pub simulated_viewport_height: Option<f32>,
    pub stage_bounds_probe: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub transcript_bounds_probe: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub bubble_widths_probe: Rc<RefCell<HashMap<u64, f32>>>,
    pub bubble_bounds_probe: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
    pub row_heights_probe: Rc<RefCell<HashMap<u64, f32>>>,
    pub selected_message_ids: Vec<u64>,
    pub select_mode_active: bool,
    pub blur_wallpaper: bool,
    pub loop_animated_stickers: bool,
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub message_meta: HashMap<u64, MessageRichMeta>,
    pub pinned_tracker: PinnedTracker,
    pub highlight_manager: HistoryViewHighlightManager,
    pub drag_area: HistoryDragArea,
    pub focus_handle: Option<FocusHandle>,
    pub search_open: bool,
    pub search_focus_seq: u64,
    pub search_query: String,
    pub search_match_ids: Vec<u64>,
    pub search_match_cursor: usize,
    pub hovered_message_id: Option<u64>,
    pub hovered_gutter_id: Option<u64>,
    pub hovered_action_row_id: Option<u64>,
    pub hovered_reaction_bar_id: Option<u64>,
    pub hovered_reaction_bridge_id: Option<u64>,
    pub quick_strip_msg_id: Option<u64>,
    pub hover_grace: Option<(u64, ReactionOverlayMode)>,
    pub hover_grace_generation: u64,
    pub reaction_picker_msg_id: Option<u64>,
    pub text_selection: Option<MessageTextSelection>,
    pub text_selection_dragging_flag: Rc<Cell<bool>>,
    pub measured_text_runs: Rc<RefCell<HashMap<u64, Vec<MeasuredTextRun>>>>,
    pub(crate) pending_rich_text_click: Option<PendingRichTextClick>,
    pub revealed_spoilers: HashSet<(u64, usize)>,
    pub expanded_quotes: HashSet<(u64, usize)>,
    pub copied_code_msg: Option<u64>,
    pub more_menu_open: bool,
    pub toast_banner: Option<String>,
    pub toast_banner_gen: u64,
    pub active_fabushi_bot: Option<fabushi_proto::miniapp_contracts::FabushiBotSummaryDto>,
    pub is_bot_chat: bool,
    pub bot_activity_state: String,
    pub bot_activity_detail: Option<String>,
    pub bot_description_card: Option<String>,
    pub show_bot_start_bar: bool,
    pub is_viewer_owner_fabushi_bot: bool,
    pub pending_bot_start: bool,
    pub bot_assist_login_drafts: HashMap<String, BotAssistLoginDraft>,
    pub bot_assist_click_drafts: HashMap<String, BotAssistClickDraft>,
    pub bot_assist_domain_prompts: HashMap<String, DomainApprovalPromptState>,
    pub active_bot_card_field: Option<(String, BotAssistLoginField)>,
    pub bot_assist_ime_preedit: Option<String>,
    pub pending_bot_assist_action: Option<BotAssistCardAction>,
    pub room_agent_states: HashMap<u64, RoomAgentLiveState>,
    pub pending_stage_action: Option<StageAction>,
    pub permission_dock: ToolPermissionDock,
    pub group_member_tiles: Vec<(String, u32)>,
    pub bot_hues_by_user_id: HashMap<u64, String>,
    /// Canonical cloud bot avatar specs keyed by bot `user_id`: `(agent_id_seed, avatar_shape, avatar_color)`.
    pub bot_avatar_specs_by_user_id: HashMap<u64, (String, String, String)>,
    /// True while fetching message history for an active chat that has no cached messages yet.
    pub is_loading_history: bool,
    /// True while the initial authenticated workspace dialog list is syncing on a cold cache.
    pub is_loading_workspace: bool,
    /// Chat IDs whose history has been confirmed loaded from server or persistent cache in this session.
    pub loaded_history_chats: HashSet<u64>,
    // M3 OpenBot ConversationHeader, AgentActivity, AgentSteps, ScrollRail & Group Channel state
    pub external_header_hosted: bool,
    pub top_chrome_avatar_hosted: bool,
    pub pinned_popover_open: bool,
    pub model_picker_open: bool,
    pub model_picker: crate::components::openbot_model_picker::OpenBotModelPickerState,
    // OpenBot context utilization ring, popover & live compaction state
    pub context_usage: Option<crate::views::openbot::ContextUsageViewModel>,
    pub context_usage_by_chat: HashMap<u64, crate::views::openbot::ContextUsageViewModel>,
    pub context_popover_open: bool,
    pub context_breakdown_expanded: bool,
    pub compaction_tick_gen: u64,
    pub active_thread_id: Option<String>,
    pub thread_tabs: Vec<(String, String)>,
    pub thread_tab_seq: u64,
    pub thread_tab_menu_id: Option<String>,
    pub active_model_label: String,
    pub active_thinking_effort: String,
    pub available_models: Vec<String>,
    pub active_provider_name: String,
    pub settings_default_model: String,
    pub bot_override_model: Option<String>,
    pub model_catalog_synced: bool,
    pub model_needs_provider_selection: bool,
    pub can_override_bot_model: bool,
    pub can_edit_thinking_effort: bool,
    pub bot_activity_started_at_ms: Option<u64>,
    pub bot_activity_tick_gen: u64,
    pub bot_activity_steps_expanded: bool,
    pub live_agent_steps: Vec<AgentStepEntry>,
    pub message_agent_steps: HashMap<u64, Vec<AgentStepEntry>>,
    pub message_turn_traces: HashMap<u64, TraceWaterfallState>,
    pub message_turn_durations_ms: HashMap<u64, u64>,
    pub active_trace_modal: Option<TraceWaterfallState>,
    pub trace_modal_search_focused: bool,
    pub trace_modal_replay_gen: u64,
    pub expanded_error_msg_ids: HashSet<u64>,
    pub expanded_steps_msg_ids: HashSet<u64>,
    pub expanded_long_msg_ids: HashSet<u64>,
    pub scroll_rail_hovered: bool,
    pub scroll_rail_hovered_turn_idx: Option<usize>,
    pub peer_user_id: Option<u64>,
    pub group_member_briefs: Vec<ChannelAgentBrief>,
    pub group_header_members: Vec<crate::components::avatar::GroupHeaderMemberInfo>,
    pub chat_custom_colors: HashMap<u64, String>,
    pub chat_bg_tint_hex: Option<String>,
    pub explicit_bubble_accent_hex: Option<String>,
    pub active_side_panel_width_px: f32,
    pub channel_activity: crate::components::bloub_avatar::ChannelActivityIndicatorState,
    pub is_channel_isolated: bool,
    pub is_archived_chat: bool,
    pub provider_connected: bool,
    pub pending_model_badge: Option<String>,
    pub reduced_motion: bool,
    pub window_glass: bool,
    pub direct_dm: DirectDmState,
    pub direct_dm_draft: String,
    // Muse / Apple Messages floating side-chats popover, profile card & per-thread isolation
    pub side_chats_popover_open: bool,
    pub side_chats_pinned_open: bool,
    pub side_chats_trigger_hovered: bool,
    pub side_chats_popover_hovered: bool,
    pub side_chats_hover_close_gen: u64,
    pub side_chats_suppress_hover_until: Option<Instant>,
    pub side_chats_collapsed: bool,
    pub side_chats_search_query: String,
    pub side_chats_search_focused: bool,
    pub side_chats_trigger_bounds_probe: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub profile_popover_open: bool,
    /// Keeps the centered stage header avatar hidden while the avatar is flying to/from the edge-docked profile panel.
    pub profile_avatar_transition_hidden: bool,
    pub compact_floating_overlay: bool,
    pub draft_side_chat: bool,
    pub chat_thread_tabs: HashMap<u64, Vec<(String, String)>>,
    pub chat_active_thread_ids: HashMap<u64, String>,
    pub thread_messages: HashMap<(u64, String), Vec<MessageItemModel>>,
    /// Maps `(chat_id, server_msg_id)` -> `thread_id` for any server-backed message that belongs to a Side Chat,
    /// preventing Main Chat history fetches or WS pushes from absorbing it into Main Chat.
    pub side_chat_server_msg_owners: HashMap<(u64, u64), String>,
    // M4 Messaging Parity: Protected content, Scheduled Queue, Saved Tags, Extended Polls/Todos/Reactions
    pub no_forwards: bool,
    pub chat_no_forwards: HashMap<u64, bool>,
    pub scheduled_messages: Vec<fabushi_client::net::ScheduledMessageDto>,
    pub scheduled_queue_open: bool,
    pub pending_scheduled_action: Option<ScheduledQueueUiAction>,
    pub saved_tags: Vec<fabushi_client::net::SavedTagDto>,
    pub active_saved_tag_filter: Option<String>,
    pub pending_saved_tag_action: Option<SavedTagUiAction>,
    pub pending_poll_vote_multi: Option<(u64, Vec<u8>)>,
    pub pending_poll_retract: Option<u64>,
    pub pending_poll_close: Option<u64>,
    pub pending_poll_voters: Option<u64>,
    pub pending_todo_toggle: Option<(u64, String, bool)>,
    pub pending_todo_append_prompt: Option<u64>,
    pub pending_reaction_voters: Option<(u64, Option<String>)>,
    pub pending_via_bot_click: Option<(Option<i64>, String)>,
    // M4 Part 2: Forum topics, channel comments, broadcast bar, hashtags/mentions & filtered search
    pub is_forum_chat: bool,
    pub active_topic_id: Option<i64>,
    pub active_topic_title: Option<String>,
    pub active_topic_closed: bool,
    pub active_topic_icon_color: Option<u32>,
    pub is_channel_chat: bool,
    pub linked_discussion_chat_id: Option<u64>,
    pub can_post_in_channel: bool,
    pub active_comments_thread: Option<ActiveCommentsThread>,
    pub pending_hashtag_search: Option<String>,
    pub pending_mention_click: Option<String>,
    pub search_filter_sender_id: Option<u64>,
    pub search_sender_candidates: Vec<(u64, String)>,
    pub search_filter_date_preset: InChatDateFilter,
    pub search_filter_media_type: Option<String>,
    pub search_remote_seq: u64,
    pub pending_in_chat_search: Option<InChatSearchRequest>,
    pub search_remote_hits: Vec<(u64, String)>,
    // OC-F32: Silky Streaming (LineReveal), Follow/Anchored Scroll, RunState, Activity Capsule & Session HUD
    pub line_reveal: LineReveal,
    pub(crate) streaming_reveal_target: Option<(u64, u64)>,
    pub(crate) streaming_reveal_tick_gen: u64,
    pub(crate) streaming_reveal_ticker_active: bool,
    pub follow_machine: FollowMachine,
    pub session_run_state: SessionRunState,
    pub activity_capsule: ActivityCapsuleState,
    pub activity_clock_entity: Option<Entity<ActivityClockEntity>>,
    pub session_hud: SessionHudState,
    pub execution_popover_open: bool,
    pub execution_popover_pinned: bool,
    pub execution_badge_hovered: bool,
    pub execution_popover_hovered: bool,
    pub execution_popover_hover_close_gen: u64,
    pub execution_popover_suppress_hover_until: Option<Instant>,
    pub reading_anchor: Option<ReadingAnchor>,
    pub last_viewport_width_px: f32,
    pub pending_hud_action: Option<SessionHudAction>,
    pub pending_capsule_action: Option<ActivityCapsuleAction>,
    pub is_authenticated: bool,
    pub on_login_requested: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledQueueUiAction {
    Refresh,
    SendNow(i64),
    Edit(i64),
    Delete(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedTagUiAction {
    PromptAdd(u64),
    Remove { msg_id: u64, emoji: String },
}

impl ConversationStage {
    pub fn new() -> Self {
        let palette = TdesktopThemePalette::default();
        let mut stage = Self {
            active_chat_id: None,
            chat_title: "Select a chat".to_string(),
            chat_subtitle: String::new(),
            chat_avatar_initials: String::new(),
            chat_avatar_color: palette.input_bg,
            chat_avatar_url: None,
            pinned_message: None,
            messages: Vec::new(),
            is_inspector_open: false,
            is_bot_companion_open: false,
            pending_call_request: false,
            pending_video_call: false,
            pending_media_url: None,
            pending_open_url: None,
            pending_open_url_external: false,
            pending_open_url_force_builtin: false,
            pending_open_html_widget: None,
            pending_media_viewer: None,
            pending_media_viewer_items: None,
            pending_iv_url: None,
            pending_bot_action: None,
            pending_bot_action_msg_id: None,
            pending_bot_button_action: None,
            pending_callback_buttons: std::collections::HashSet::new(),
            streaming_bot_draft: None,
            streaming_bot_drafts_by_chat: std::collections::HashMap::new(),
            pending_edit_message: None,
            pending_forward_message_ids: None,
            pending_delete_message_ids: None,
            pending_pin_toggle: None,
            pending_translate_message_id: None,
            pending_poll_vote: None,
            pending_reaction_toggle: None,
            pending_reaction_actions: VecDeque::new(),
            pending_voice_playback: None,
            pending_video_note_playback: None,
            pending_download_url: None,
            pending_dropped_paths: None,
            pending_open_profile_peer_id: None,
            pending_clear_history: false,
            pending_export_chat: false,
            pending_toggle_mute: false,
            pending_change_wallpaper: false,
            pending_toggle_pin_chat: false,
            pending_set_ttl_seconds: None,
            pending_toggle_block_peer: false,
            pending_delete_or_leave_chat: false,
            is_muted_chat: false,
            is_pinned_chat: false,
            is_peer_blocked: false,
            is_group_chat: false,
            is_saved_messages: false,
            message_ttl_seconds: 0,
            ttl_submenu_open: false,
            chat_histories: std::collections::HashMap::new(),
            local_message_anchors: std::collections::HashMap::new(),
            pending_local_bot_nonces: std::collections::HashSet::new(),
            hydrated_stale_browser_card_ids: std::collections::HashSet::new(),
            chat_pinned_messages: std::collections::HashMap::new(),
            chat_pinned_entries: std::collections::HashMap::new(),
            message_expirations: std::collections::HashMap::new(),
            scroll_handle: ScrollHandle::new(),
            row_height_cache: RowHeightCache::new(),
            is_anchored_to_bottom: true,
            chat_scroll_positions: std::collections::HashMap::new(),
            unread_incoming_count: 0,
            unread_anchor_msg_id: None,
            active_context_menu: None,
            context_menu_reactions_expanded: false,
            pending_reply: None,
            simulated_max_offset: None,
            simulated_viewport_height: None,
            stage_bounds_probe: Rc::new(Cell::new(None)),
            transcript_bounds_probe: Rc::new(Cell::new(None)),
            bubble_widths_probe: Rc::new(RefCell::new(HashMap::new())),
            bubble_bounds_probe: Rc::new(RefCell::new(HashMap::new())),
            row_heights_probe: Rc::new(RefCell::new(HashMap::new())),
            selected_message_ids: Vec::new(),
            select_mode_active: false,
            blur_wallpaper: false,
            loop_animated_stickers: true,
            palette,
            lang_id: "en".to_string(),
            message_meta: HashMap::new(),
            pinned_tracker: PinnedTracker::new(false),
            highlight_manager: HistoryViewHighlightManager::new(),
            drag_area: HistoryDragArea::new(),
            focus_handle: None,
            search_open: false,
            search_focus_seq: 0,
            search_query: String::new(),
            search_match_ids: Vec::new(),
            search_match_cursor: 0,
            hovered_message_id: None,
            hovered_gutter_id: None,
            hovered_action_row_id: None,
            hovered_reaction_bar_id: None,
            hovered_reaction_bridge_id: None,
            quick_strip_msg_id: None,
            hover_grace: None,
            hover_grace_generation: 0,
            reaction_picker_msg_id: None,
            text_selection: None,
            text_selection_dragging_flag: Rc::new(Cell::new(false)),
            measured_text_runs: Rc::new(RefCell::new(HashMap::new())),
            pending_rich_text_click: None,
            revealed_spoilers: HashSet::new(),
            expanded_quotes: HashSet::new(),
            copied_code_msg: None,
            more_menu_open: bool::default(),
            toast_banner: None,
            toast_banner_gen: 0,
            active_fabushi_bot: None,
            is_bot_chat: false,
            bot_activity_state: "idle".to_string(),
            bot_activity_detail: None,
            bot_description_card: None,
            show_bot_start_bar: false,
            is_viewer_owner_fabushi_bot: false,
            pending_bot_start: false,
            bot_assist_login_drafts: HashMap::new(),
            bot_assist_click_drafts: HashMap::new(),
            bot_assist_domain_prompts: HashMap::new(),
            active_bot_card_field: None,
            bot_assist_ime_preedit: None,
            pending_bot_assist_action: None,
            room_agent_states: HashMap::new(),
            pending_stage_action: None,
            permission_dock: ToolPermissionDock::new(0),
            group_member_tiles: Vec::new(),
            bot_hues_by_user_id: HashMap::new(),
            bot_avatar_specs_by_user_id: HashMap::new(),
            is_loading_history: false,
            is_loading_workspace: false,
            loaded_history_chats: HashSet::new(),
            external_header_hosted: false,
            top_chrome_avatar_hosted: false,
            pinned_popover_open: false,
            model_picker_open: false,
            model_picker: crate::components::openbot_model_picker::OpenBotModelPickerState::default(
            ),
            context_usage: None,
            context_usage_by_chat: HashMap::new(),
            context_popover_open: false,
            context_breakdown_expanded: false,
            compaction_tick_gen: 0,
            active_thread_id: None,
            thread_tabs: Vec::new(),
            thread_tab_seq: 0,
            thread_tab_menu_id: None,
            active_model_label: String::new(),
            active_thinking_effort: String::new(),
            available_models: Vec::new(),
            active_provider_name: String::new(),
            settings_default_model: String::new(),
            bot_override_model: None,
            model_catalog_synced: false,
            model_needs_provider_selection: false,
            can_override_bot_model: false,
            can_edit_thinking_effort: false,
            bot_activity_started_at_ms: None,
            bot_activity_tick_gen: 0,
            bot_activity_steps_expanded: false,
            live_agent_steps: Vec::new(),
            message_agent_steps: HashMap::new(),
            message_turn_traces: HashMap::new(),
            message_turn_durations_ms: HashMap::new(),
            active_trace_modal: None,
            trace_modal_search_focused: false,
            trace_modal_replay_gen: 0,
            expanded_error_msg_ids: HashSet::new(),
            expanded_steps_msg_ids: HashSet::new(),
            expanded_long_msg_ids: HashSet::new(),
            scroll_rail_hovered: false,
            scroll_rail_hovered_turn_idx: None,
            peer_user_id: None,
            group_member_briefs: Vec::new(),
            group_header_members: Vec::new(),
            chat_custom_colors: HashMap::new(),
            chat_bg_tint_hex: None,
            explicit_bubble_accent_hex: None,
            active_side_panel_width_px: 0.0,
            channel_activity:
                crate::components::bloub_avatar::ChannelActivityIndicatorState::default(),
            is_channel_isolated: false,
            is_archived_chat: false,
            provider_connected: true,
            pending_model_badge: None,
            reduced_motion: false,
            window_glass: false,
            direct_dm: DirectDmState::default(),
            direct_dm_draft: String::new(),
            side_chats_popover_open: false,
            side_chats_pinned_open: false,
            side_chats_trigger_hovered: false,
            side_chats_popover_hovered: false,
            side_chats_hover_close_gen: 0,
            side_chats_suppress_hover_until: None,
            side_chats_collapsed: false,
            side_chats_search_query: String::new(),
            side_chats_search_focused: false,
            side_chats_trigger_bounds_probe: Rc::new(Cell::new(None)),
            profile_popover_open: false,
            profile_avatar_transition_hidden: false,
            compact_floating_overlay: false,
            draft_side_chat: false,
            chat_thread_tabs: HashMap::new(),
            chat_active_thread_ids: HashMap::new(),
            thread_messages: HashMap::new(),
            side_chat_server_msg_owners: HashMap::new(),
            no_forwards: false,
            chat_no_forwards: HashMap::new(),
            scheduled_messages: Vec::new(),
            scheduled_queue_open: false,
            pending_scheduled_action: None,
            saved_tags: Vec::new(),
            active_saved_tag_filter: None,
            pending_saved_tag_action: None,
            pending_poll_vote_multi: None,
            pending_poll_retract: None,
            pending_poll_close: None,
            pending_poll_voters: None,
            pending_todo_toggle: None,
            pending_todo_append_prompt: None,
            pending_reaction_voters: None,
            pending_via_bot_click: None,
            is_forum_chat: false,
            active_topic_id: None,
            active_topic_title: None,
            active_topic_closed: false,
            active_topic_icon_color: None,
            is_channel_chat: false,
            linked_discussion_chat_id: None,
            can_post_in_channel: true,
            active_comments_thread: None,
            pending_hashtag_search: None,
            pending_mention_click: None,
            search_filter_sender_id: None,
            search_sender_candidates: Vec::new(),
            search_filter_date_preset: InChatDateFilter::Any,
            search_filter_media_type: None,
            search_remote_seq: 0,
            pending_in_chat_search: None,
            search_remote_hits: Vec::new(),
            line_reveal: LineReveal::new(LineRevealConfig::default()),
            streaming_reveal_target: None,
            streaming_reveal_tick_gen: 0,
            streaming_reveal_ticker_active: false,
            follow_machine: FollowMachine::new(),
            session_run_state: SessionRunState::Idle,
            activity_capsule: ActivityCapsuleState::new(),
            activity_clock_entity: None,
            session_hud: SessionHudState::new(),
            execution_popover_open: false,
            execution_popover_pinned: false,
            execution_badge_hovered: false,
            execution_popover_hovered: false,
            execution_popover_hover_close_gen: 0,
            execution_popover_suppress_hover_until: None,
            reading_anchor: None,
            last_viewport_width_px: 0.0,
            pending_hud_action: None,
            pending_capsule_action: None,
            is_authenticated: false,
            on_login_requested: None,
        };
        stage.row_height_cache.rebuild_prefix_sums(&stage.messages);
        stage
    }

    pub fn set_authenticated(&mut self, authenticated: bool, cx: &mut Context<Self>) {
        self.is_authenticated = authenticated;
        cx.notify();
    }

    pub fn set_on_login_requested(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_login_requested = Some(Rc::new(cb));
    }

    // -----------------------------------------------------------------------
    // OC-F32: LineReveal Causal Drip, Follow/Anchored Scroll, RunState & HUD
    // -----------------------------------------------------------------------

    /// Updates `reduced_motion` and reconfigures [`LineReveal`] so reduced-motion mode
    /// flushes buffered text immediately without stalling stream completion.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
        let cfg = *self.line_reveal.config();
        self.line_reveal.set_config(LineRevealConfig::new(
            cfg.refresh_hz,
            cfg.end_drain_ms,
            reduced,
        ));
        if reduced {
            self.streaming_reveal_target = None;
            self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
            self.streaming_reveal_ticker_active = false;
        }
    }

    /// Feeds an incremental streaming delta through [`LineReveal`] and returns the
    /// Markdown/UTF-8 snapped visible text slice.
    pub fn push_streaming_delta(
        &mut self,
        message_id: &str,
        delta: &str,
        observed_dt_ms: Option<f32>,
    ) -> &str {
        if self.line_reveal.full_text().is_empty() && !self.line_reveal.has_seen(message_id) {
            self.line_reveal.start_message(message_id, "", false);
        }
        self.line_reveal.push_delta(delta, observed_dt_ms);
        self.line_reveal.visible_text()
    }

    /// Advances the causal adaptive drip cursor by `dt_ms` milliseconds.
    pub fn advance_line_reveal(&mut self, dt_ms: f32) -> &str {
        let _ = self.line_reveal.tick(dt_ms);
        if !self.line_reveal.needs_animation_frame() {
            self.streaming_reveal_target = None;
        }
        self.line_reveal.visible_text()
    }

    /// Signals terminal stream completion, arming the 80ms linear drain (or immediate flush
    /// under `reduced_motion`) and marking the message ID seen to prevent replay.
    pub fn finish_streaming_reveal(&mut self) {
        self.line_reveal.finish();
        if !self.line_reveal.needs_animation_frame() {
            self.streaming_reveal_target = None;
            self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
            self.streaming_reveal_ticker_active = false;
        }
    }

    /// Immediately drains and clears any active streaming reveal overlay so the
    /// canonical message text renders 100% verbatim without waiting for animation frames.
    pub fn flush_streaming_reveal(&mut self) {
        self.line_reveal.finish();
        let _ = self.line_reveal.tick(10_000.0);
        self.streaming_reveal_target = None;
        self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
        self.streaming_reveal_ticker_active = false;
    }

    /// Returns `true` when [`LineReveal`] has fully drained all buffered streaming bytes.
    pub fn is_streaming_reveal_complete(&self) -> bool {
        !self.line_reveal.needs_animation_frame()
    }

    /// Returns the transient drip-revealed slice for `msg_id` while that message is actively
    /// streaming. Returns `None` once finalized, drained, switched away, or mismatched so
    /// canonical message text always renders verbatim with zero truncation.
    pub fn streaming_reveal_display_text<'a>(
        &'a self,
        msg_id: u64,
        full_text: &'a str,
    ) -> Option<&'a str> {
        if self.reduced_motion {
            return None;
        }
        let (target_chat_id, target_msg_id) = self.streaming_reveal_target?;
        if self.active_chat_id != Some(target_chat_id) || target_msg_id != msg_id {
            return None;
        }
        if !self.line_reveal.needs_animation_frame() {
            return None;
        }
        if self.line_reveal.full_text() != full_text {
            return None;
        }
        let vis = self.line_reveal.visible_text();
        if vis.is_empty() {
            let snapped = snap_stream_slice(full_text, full_text.len());
            if snapped > 0 && snapped < full_text.len() {
                Some(&full_text[..snapped])
            } else {
                None
            }
        } else if vis.len() < full_text.len() {
            Some(vis)
        } else {
            None
        }
    }

    /// Returns `true` if `(chat_id, msg_id)` is owned by a Side Chat rather than Main Chat.
    pub fn is_side_chat_server_message(&self, chat_id: u64, msg_id: u64) -> bool {
        self.side_chat_server_msg_owners
            .contains_key(&(chat_id, msg_id))
    }

    /// Returns `true` if `msg_id` exists in `(chat_id, thread_id)`'s active transcript or backing store.
    pub fn has_message_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
    ) -> bool {
        if self.is_viewing_thread(chat_id, thread_id) && self.messages.iter().any(|m| m.id == msg_id)
        {
            return true;
        }
        match thread_id {
            Some(tid) => self
                .thread_messages
                .get(&(chat_id, tid.to_string()))
                .is_some_and(|hist| hist.iter().any(|m| m.id == msg_id)),
            None => self
                .chat_histories
                .get(&chat_id)
                .is_some_and(|hist| hist.iter().any(|m| m.id == msg_id)),
        }
    }

    /// Returns `true` if `msg_id` currently exists in `chat_id`'s Main Chat transcript or cached history.
    pub fn has_message_in_chat(&self, chat_id: u64, msg_id: u64) -> bool {
        self.has_message_in_thread(chat_id, None, msg_id)
    }

    /// Returns `true` if `msg_id` is currently the last non-local message in `(chat_id, thread_id)`
    /// (ensuring finalized bot answers never overwrite an earlier slot above newer bubbles).
    pub fn is_latest_message_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
    ) -> bool {
        let last_non_local = |list: &[MessageItemModel]| -> Option<u64> {
            list.iter()
                .rev()
                .find(|m| !m.is_local_only())
                .map(|m| m.id)
        };
        if self.is_viewing_thread(chat_id, thread_id) {
            last_non_local(&self.messages) == Some(msg_id)
        } else {
            match thread_id {
                Some(tid) => self
                    .thread_messages
                    .get(&(chat_id, tid.to_string()))
                    .and_then(|h| last_non_local(h))
                    == Some(msg_id),
                None => self
                    .chat_histories
                    .get(&chat_id)
                    .and_then(|h| last_non_local(h))
                    == Some(msg_id),
            }
        }
    }

    /// Returns `true` if `msg_id` is currently the last non-local message in `chat_id`'s Main Chat.
    pub fn is_latest_message_in_chat(&self, chat_id: u64, msg_id: u64) -> bool {
        self.is_latest_message_in_thread(chat_id, None, msg_id)
    }

    /// Ensures a lightweight ~60fps GPUI timer is running while [`LineReveal`] has unrevealed
    /// streaming bytes, draining them smoothly into the visible bubble and stopping cleanly
    /// once complete.
    pub fn ensure_streaming_reveal_ticker(&mut self, cx: &mut Context<Self>) {
        if self.reduced_motion
            || self.streaming_reveal_target.is_none()
            || !self.line_reveal.needs_animation_frame()
        {
            self.streaming_reveal_target = None;
            self.streaming_reveal_ticker_active = false;
            return;
        }
        if self.streaming_reveal_ticker_active {
            return;
        }
        self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
        let tick_gen = self.streaming_reveal_tick_gen;
        self.streaming_reveal_ticker_active = true;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut last_tick = std::time::Instant::now();
            loop {
                app.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let now = std::time::Instant::now();
                let dt_ms = (now.saturating_duration_since(last_tick).as_secs_f32() * 1000.0)
                    .clamp(4.0, 100.0);
                last_tick = now;
                let keep_going = weak
                    .update(app, |this, cx| {
                        if this.streaming_reveal_tick_gen != tick_gen
                            || this.streaming_reveal_target.is_none()
                            || this.reduced_motion
                        {
                            this.streaming_reveal_ticker_active = false;
                            return false;
                        }
                        let _ = this.line_reveal.tick(dt_ms);
                        if let Some((cid, mid)) = this.streaming_reveal_target {
                            if this.active_chat_id == Some(cid) {
                                if let Some(pos) = this.messages.iter().rposition(|m| m.id == mid) {
                                    this.row_heights_probe.borrow_mut().remove(&mid);
                                    this.row_height_cache
                                        .update_row_height_for_index(&this.messages, pos);
                                    if this.is_anchored_to_bottom {
                                        this.scroll_to_bottom();
                                    }
                                }
                            }
                        }
                        if !this.line_reveal.needs_animation_frame() {
                            this.streaming_reveal_target = None;
                            this.streaming_reveal_ticker_active = false;
                            cx.notify();
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Returns a UTF-8 and Markdown-safe preview slice using [`snap_stream_slice`].
    pub fn snap_markdown_preview(text: &str, target_bytes: usize) -> &str {
        let end = snap_stream_slice(text, target_bytes);
        &text[..end]
    }

    /// Current scroll distance from the live transcript bottom measured in viewport heights.
    pub fn current_screens_from_bottom(&self) -> f32 {
        let vp_h = self.effective_viewport_height().max(1.0);
        f32::from(self.distance_from_bottom()) / vp_h
    }

    fn current_session_key(&self) -> String {
        match (self.active_chat_id, self.active_thread_id.as_deref()) {
            (Some(cid), Some(tid)) => format!("chat:{cid}:thread:{tid}"),
            (Some(cid), None) => format!("chat:{cid}"),
            (None, _) => "session:none".to_string(),
        }
    }

    fn capture_reading_anchor(&self, explicit_key: Option<String>) -> ReadingAnchor {
        let scroll_y = f32::from(-self.scroll_handle.offset().y).max(0.0);
        let anchor_key = explicit_key.unwrap_or_else(|| {
            let (start_idx, _) = self.row_height_cache.visible_range(
                scroll_y,
                self.effective_viewport_height(),
                0.0,
                self.messages.len(),
            );
            self.messages
                .get(start_idx)
                .map(|m| format!("msg:{}", m.id))
                .unwrap_or_else(|| "top".to_string())
        });
        ReadingAnchor {
            session_id: self.current_session_key(),
            anchor_key,
            scroll_y,
        }
    }

    /// Synchronizes [`FollowMachine`] with the user's current scroll position and records
    /// `(session_id, anchor_key, scroll_y)` when detached.
    pub fn sync_follow_on_scroll(&mut self) -> FollowEffect {
        let at_bottom = self.is_at_bottom();
        let screens_from_bottom = self.current_screens_from_bottom();
        let effect = self.follow_machine.step(FollowEvent::UserScrolled {
            at_bottom,
            screens_from_bottom,
        });
        self.is_anchored_to_bottom = self.follow_machine.is_following();
        if at_bottom {
            self.reading_anchor = None;
        } else {
            self.reading_anchor = Some(self.capture_reading_anchor(None));
        }
        effect
    }

    /// Handles a collapsible reasoning/tool/code disclosure toggle without scroll jumping,
    /// anchoring the toggled card via [`FollowState::Anchored`] / [`FollowEffect::KeepAnchorOnScreen`].
    pub fn notify_disclosure_toggled(&mut self, key: impl Into<String>) -> FollowEffect {
        let key_str = key.into();
        let at_bottom = self.is_at_bottom();
        let screens_from_bottom = self.current_screens_from_bottom();
        let effect = self.follow_machine.step(FollowEvent::DisclosureToggled {
            key: key_str.clone(),
            at_bottom,
            screens_from_bottom,
        });
        self.is_anchored_to_bottom = self.follow_machine.is_following();
        match &effect {
            FollowEffect::ScrollToBottom => {
                self.reading_anchor = None;
                self.scroll_to_bottom();
            }
            FollowEffect::KeepAnchorOnScreen(anchor_key) => {
                self.reading_anchor = Some(self.capture_reading_anchor(Some(anchor_key.clone())));
            }
            FollowEffect::None => {}
        }
        effect
    }

    /// Preserves the exact `(session_id, anchor_key, scroll_y)` reading anchor across viewport
    /// resizes (including crossing the narrow `<768px` breakpoint).
    pub fn handle_viewport_resize(&mut self, new_width_px: f32) -> FollowEffect {
        let prev_width = self.last_viewport_width_px;
        let crossed_narrow = prev_width > 0.0
            && ((prev_width >= NARROW_VIEWPORT_BREAKPOINT_PX
                && new_width_px < NARROW_VIEWPORT_BREAKPOINT_PX)
                || (prev_width < NARROW_VIEWPORT_BREAKPOINT_PX
                    && new_width_px >= NARROW_VIEWPORT_BREAKPOINT_PX));
        self.last_viewport_width_px = new_width_px;

        let preserved = if matches!(self.follow_machine.state(), FollowState::Following) {
            None
        } else {
            let anchor = self
                .reading_anchor
                .clone()
                .unwrap_or_else(|| self.capture_reading_anchor(None));
            if crossed_narrow || self.reading_anchor.is_none() {
                self.reading_anchor = Some(anchor.clone());
            }
            Some(anchor.anchor_key)
        };

        let effect = self.follow_machine.step(FollowEvent::ViewportResized {
            preserve_key: preserved,
        });
        match &effect {
            FollowEffect::ScrollToBottom => self.scroll_to_bottom(),
            FollowEffect::KeepAnchorOnScreen(_) => {
                if let Some(anchor) = &self.reading_anchor {
                    if anchor.session_id == self.current_session_key() {
                        self.scroll_handle
                            .set_offset(Point::new(px(0.0), px(-anchor.scroll_y)));
                    }
                }
            }
            FollowEffect::None => {}
        }
        effect
    }

    /// Re-attaches [`FollowMachine`] to the live bottom edge and scrolls to the latest message.
    pub fn jump_to_latest(&mut self) {
        let _ = self.follow_machine.step(FollowEvent::JumpToLatest);
        self.reading_anchor = None;
        self.scroll_to_bottom();
    }

    /// Returns `true` strictly when detached/anchored more than `JUMP_TO_LATEST_THRESHOLD_SCREENS`
    /// (`> 1.0` viewport) above the live bottom edge.
    pub fn show_jump_to_latest_pill(&self) -> bool {
        let _ = JUMP_TO_LATEST_THRESHOLD_SCREENS;
        self.follow_machine.show_jump_to_latest()
    }

    /// Applies an authoritative [`RunEvent`] across [`SessionRunState`], [`ActivityCapsuleState`],
    /// and [`SessionHudState`], enforcing the `SessionRunState::Stopping` freeze.
    pub fn apply_session_run_event(&mut self, event: RunEvent, now_ms: u64) -> bool {
        let changed = self.activity_capsule.apply_run_event(event, now_ms);
        self.session_run_state = self.activity_capsule.run_state.clone();
        self.session_hud
            .sync_run_state(self.session_run_state.clone());
        changed
    }

    /// Requests stop on the active turn, freezing [`SessionRunState::Stopping`].
    pub fn request_stop_active_turn(&mut self, now_ms: u64) -> bool {
        self.apply_session_run_event(RunEvent::StopRequested { now_ms }, now_ms)
    }

    /// Safe `Ctrl+B` background detach handler: strict no-op unless `can_background()` is `true`.
    pub fn try_background_detach(&mut self) -> bool {
        if !self.session_run_state.can_background() {
            return false;
        }
        let detached = self.activity_capsule.try_background_detach();
        self.session_run_state = self.activity_capsule.run_state.clone();
        self.session_hud
            .sync_run_state(self.session_run_state.clone());
        detached
    }

    pub fn set_hud_agent_mode(&mut self, mode: AgentMode) {
        self.session_hud.set_agent_mode(mode);
    }

    pub fn cycle_hud_agent_mode(&mut self, reverse: bool) -> AgentMode {
        self.session_hud.cycle_agent_mode(reverse)
    }

    pub fn take_pending_hud_action(&mut self) -> Option<SessionHudAction> {
        self.pending_hud_action.take()
    }

    pub fn take_pending_capsule_action(&mut self) -> Option<ActivityCapsuleAction> {
        self.pending_capsule_action.take()
    }

    pub fn active_saved_tag_message_ids(&self) -> Option<HashSet<u64>> {
        if !self.is_saved_messages {
            return None;
        }
        let active = self.active_saved_tag_filter.as_deref()?;
        let tag = self.saved_tags.iter().find(|t| t.emoji == active)?;
        Some(
            tag.message_ids
                .iter()
                .filter_map(|&id| u64::try_from(id).ok())
                .collect(),
        )
    }

    pub fn set_chat_no_forwards(&mut self, chat_id: u64, restricted: bool) {
        self.chat_no_forwards.insert(chat_id, restricted);
        if self.active_chat_id == Some(chat_id) {
            self.no_forwards = restricted;
        }
    }

    pub fn is_chat_no_forwards(&self, chat_id: u64) -> bool {
        (self.active_chat_id == Some(chat_id) && self.no_forwards)
            || self
                .chat_no_forwards
                .get(&chat_id)
                .copied()
                .unwrap_or(false)
    }

    /// Closes the topic-switcher popover and resets its hover/pin tracking state cleanly.
    pub fn close_side_chats_popover(&mut self) {
        self.side_chats_popover_open = false;
        self.side_chats_pinned_open = false;
        self.side_chats_search_focused = false;
        self.side_chats_trigger_hovered = false;
        self.side_chats_popover_hovered = false;
        self.side_chats_hover_close_gen = self.side_chats_hover_close_gen.wrapping_add(1);
    }

    /// Dismisses the topic-switcher popover due to an explicit user action (close button,
    /// Escape, outside click, topic selection) with a brief hover cooldown so a stationary
    /// pointer over the name pill does not immediately bounce it back open.
    pub fn dismiss_side_chats_popover(&mut self) {
        self.close_side_chats_popover();
        self.side_chats_suppress_hover_until = Some(Instant::now() + Duration::from_millis(280));
    }

    /// Returns `true` when the topic-switcher popover is open solely from hover and neither
    /// the name pill trigger nor the popover card is hovered (eligible for grace auto-close).
    pub fn should_schedule_side_chats_hover_close(&self) -> bool {
        self.side_chats_popover_open
            && !self.side_chats_pinned_open
            && !self.side_chats_search_focused
            && !self.side_chats_trigger_hovered
            && !self.side_chats_popover_hovered
    }

    /// Updates the Session HUD execution location badge/popover state for the active chat.
    pub fn set_execution_location(
        &mut self,
        info: Option<ExecutionLocationHudState>,
        cx: &mut Context<Self>,
    ) {
        let prev_bot = self
            .session_hud
            .execution_location
            .as_ref()
            .map(|e| e.bot_user_id);
        let next_bot = info.as_ref().map(|e| e.bot_user_id);
        let changed = self.session_hud.set_execution_location(info);
        if next_bot.is_none() || (prev_bot.is_some() && prev_bot != next_bot) {
            self.close_execution_popover();
        }
        if changed {
            cx.notify();
        }
    }

    /// Closes the Execution Location popover and resets its hover/pin state cleanly.
    pub fn close_execution_popover(&mut self) {
        self.execution_popover_open = false;
        self.execution_popover_pinned = false;
        self.execution_badge_hovered = false;
        self.execution_popover_hovered = false;
        self.execution_popover_hover_close_gen =
            self.execution_popover_hover_close_gen.wrapping_add(1);
    }

    /// Dismisses the Execution Location popover due to an explicit user action with a brief hover cooldown.
    pub fn dismiss_execution_popover(&mut self) {
        self.close_execution_popover();
        self.execution_popover_suppress_hover_until =
            Some(Instant::now() + Duration::from_millis(280));
    }

    /// Returns `true` when the Execution Location popover is open solely from hover and neither
    /// the status pill nor the popover card is hovered.
    pub fn should_schedule_execution_hover_close(&self) -> bool {
        self.execution_popover_open
            && !self.execution_popover_pinned
            && !self.execution_badge_hovered
            && !self.execution_popover_hovered
    }

    /// Synchronizes live human 1:1 DM composer input into [`DirectDmState`] (`UI-F10-06`).
    pub fn sync_direct_dm_input(&mut self, draft: &str, now_ms: u64) {
        self.direct_dm_draft = draft.to_string();
        if !self.is_bot_chat && !self.is_group_chat && self.active_fabushi_bot.is_none() {
            self.direct_dm.on_text_input(draft, now_ms);
        } else {
            self.direct_dm.typing_active = false;
            self.direct_dm.last_typing_ms = None;
        }
    }

    /// Returns the display title of the currently active side chat, if any.
    pub fn active_thread_label(&self) -> Option<&str> {
        let tid = self.active_thread_id.as_deref()?;
        self.thread_tabs
            .iter()
            .find(|(id, _)| id == tid)
            .map(|(_, lbl)| lbl.as_str())
    }

    /// Auto-titles a freshly created default-named side chat from its first user message.
    pub fn maybe_auto_title_thread(&mut self, thread_id: &str, first_text: &str) {
        let trimmed = first_text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some((_, lbl)) = self.thread_tabs.iter_mut().find(|(id, _)| id == thread_id) {
            let is_default = lbl.starts_with("旁聊 #")
                || lbl.starts_with("新对话 #")
                || lbl.starts_with("Side chat #")
                || lbl.starts_with("Thread #");
            if is_default {
                let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
                let mut short: String = first_line.chars().take(24).collect();
                if first_line.chars().count() > 24 {
                    short.push('…');
                }
                if !short.is_empty() {
                    *lbl = short;
                }
            }
        }
        if let Some(cid) = self.active_chat_id {
            self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
        }
    }

    /// Opens a clean blank draft side-chat canvas without creating a side-chat list entry yet.
    /// The side chat is only materialized in `thread_tabs` once the user sends their first message.
    pub fn begin_draft_side_chat(&mut self) {
        if let Some(cid) = self.active_chat_id {
            if !self.draft_side_chat {
                if let Some(prev_tid) = self.active_thread_id.clone() {
                    self.thread_messages
                        .insert((cid, prev_tid), self.messages.clone());
                } else {
                    self.chat_histories.insert(cid, self.messages.clone());
                }
            }
        }
        self.active_thread_id = None;
        self.draft_side_chat = true;
        self.clear_text_selection();
        self.messages.clear();
        self.unread_incoming_count = 0;
        self.unread_anchor_msg_id = None;
        self.thread_tab_menu_id = None;
        self.dismiss_side_chats_popover();
        self.row_height_cache.mark_dirty();
        self.scroll_to_bottom();
    }

    /// Materializes a pending draft side chat into `thread_tabs` when the first outgoing message is sent.
    pub fn materialize_draft_side_chat(&mut self, first_text: Option<&str>) -> String {
        let next_num = self.next_thread_tab_number();
        self.thread_tab_seq = next_num as u64;
        let tid = format!("thread-{next_num}");
        let derived_title = first_text
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|trimmed| {
                let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
                let mut short: String = first_line.chars().take(24).collect();
                if first_line.chars().count() > 24 {
                    short.push('…');
                }
                short
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if self.lang_id.starts_with("zh") {
                    format!("旁聊 #{next_num}")
                } else {
                    format!("Side chat #{next_num}")
                }
            });
        self.thread_tabs.push((tid.clone(), derived_title));
        if let Some(cid) = self.active_chat_id {
            self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
            self.chat_active_thread_ids.insert(cid, tid.clone());
        }
        self.draft_side_chat = false;
        self.active_thread_id = Some(tid.clone());
        tid
    }

    /// Persists the current thread's messages and switches the visible timeline to `next_thread_id`
    /// (`None` = Main Chat, `Some(tid)` = Side Chat).
    pub fn select_thread_with_messages(&mut self, next_thread_id: Option<String>) {
        if !self.draft_side_chat && self.active_thread_id == next_thread_id {
            return;
        }
        self.hovered_message_id = None;
        self.hovered_gutter_id = None;
        self.hovered_action_row_id = None;
        self.hovered_reaction_bar_id = None;
        self.hovered_reaction_bridge_id = None;
        self.quick_strip_msg_id = None;
        self.hover_grace = None;
        self.hover_grace_generation = self.hover_grace_generation.wrapping_add(1);
        self.flush_streaming_reveal();
        self.clear_text_selection();
        self.measured_text_runs.borrow_mut().clear();
        self.bubble_widths_probe.borrow_mut().clear();
        self.bubble_bounds_probe.borrow_mut().clear();
        self.row_heights_probe.borrow_mut().clear();
        self.row_height_cache.measured_heights.clear();
        if let Some(cid) = self.active_chat_id {
            if !self.draft_side_chat {
                if let Some(prev_tid) = self.active_thread_id.clone() {
                    self.thread_messages
                        .insert((cid, prev_tid), self.messages.clone());
                } else {
                    self.chat_histories.insert(cid, self.messages.clone());
                }
            }
            self.draft_side_chat = false;
            self.active_thread_id = next_thread_id.clone();
            if let Some(ref tid) = next_thread_id {
                self.chat_active_thread_ids.insert(cid, tid.clone());
                self.is_loading_history = false;
                self.messages = self
                    .thread_messages
                    .get(&(cid, tid.clone()))
                    .cloned()
                    .unwrap_or_default();
            } else {
                self.chat_active_thread_ids.remove(&cid);
                self.messages = self.chat_histories.get(&cid).cloned().unwrap_or_default();
                if !self.messages.is_empty() || self.loaded_history_chats.contains(&cid) {
                    self.is_loading_history = false;
                }
            }
            self.row_height_cache.mark_dirty();
            self.scroll_to_bottom();
        } else {
            self.draft_side_chat = false;
            self.active_thread_id = next_thread_id;
        }
    }

    /// Returns the next monotonic display index (`1, 2, 3, ...`) for a new conversation tab,
    /// avoiding duplicate IDs or labels after earlier tabs are deleted.
    pub fn next_thread_tab_number(&self) -> usize {
        let max_existing = self
            .thread_tabs
            .iter()
            .filter_map(|(tid, _)| tid.strip_prefix("thread-")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        (self.thread_tab_seq.max(max_existing) + 1) as usize
    }

    /// Appends a new side-chat thread and focuses it cleanly with an isolated message timeline.
    pub fn append_and_focus_thread_tab(&mut self, title: impl Into<String>) -> String {
        let next_num = self.next_thread_tab_number();
        self.thread_tab_seq = next_num as u64;
        let tid = format!("thread-{next_num}");
        self.thread_tabs.push((tid.clone(), title.into()));
        if let Some(cid) = self.active_chat_id {
            self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
        }
        self.select_thread_with_messages(Some(tid.clone()));
        self.thread_tab_menu_id = None;
        self.dismiss_side_chats_popover();
        tid
    }

    /// Deletes a side-thread / new-conversation tab by `thread_id` and smoothly shifts focus
    /// to an adjacent tab or back to the main conversation (`active_thread_id = None`).
    pub fn remove_thread_tab(&mut self, thread_id: &str) -> Option<(String, String)> {
        let pos = self
            .thread_tabs
            .iter()
            .position(|(tid, _)| tid == thread_id)?;
        let removed = self.thread_tabs.remove(pos);
        if let Some(cid) = self.active_chat_id {
            self.thread_messages.remove(&(cid, thread_id.to_string()));
            self.side_chat_server_msg_owners
                .retain(|(c, _), owner| !(*c == cid && owner == thread_id));
            if self.thread_tabs.is_empty() {
                self.chat_thread_tabs.remove(&cid);
            } else {
                self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
            }
        }
        if self.thread_tab_menu_id.as_deref() == Some(thread_id) {
            self.thread_tab_menu_id = None;
        }
        if self.active_thread_id.as_deref() == Some(thread_id) {
            let next_tid = if self.thread_tabs.is_empty() {
                None
            } else if pos > 0 {
                self.thread_tabs.get(pos - 1).map(|(tid, _)| tid.clone())
            } else {
                self.thread_tabs.first().map(|(tid, _)| tid.clone())
            };
            self.active_thread_id = next_tid.clone();
            self.flush_streaming_reveal();
            if let Some(cid) = self.active_chat_id {
                if let Some(ref tid) = next_tid {
                    self.chat_active_thread_ids.insert(cid, tid.clone());
                    self.messages = self
                        .thread_messages
                        .get(&(cid, tid.clone()))
                        .cloned()
                        .unwrap_or_default();
                } else {
                    self.chat_active_thread_ids.remove(&cid);
                    self.messages = self.chat_histories.get(&cid).cloned().unwrap_or_default();
                }
                self.row_height_cache.measured_heights.clear();
                self.row_height_cache.mark_dirty();
                self.scroll_to_bottom();
            }
        }
        Some(removed)
    }

    /// Deletes all side-thread tabs other than `keep_thread_id` (matching OpenBot `Close others`).
    pub fn remove_other_thread_tabs(&mut self, keep_thread_id: &str) -> usize {
        let before = self.thread_tabs.len();
        let removed_ids: Vec<String> = self
            .thread_tabs
            .iter()
            .filter(|(tid, _)| tid != keep_thread_id)
            .map(|(tid, _)| tid.clone())
            .collect();
        self.thread_tabs.retain(|(tid, _)| tid == keep_thread_id);
        let removed = before.saturating_sub(self.thread_tabs.len());
        if let Some(cid) = self.active_chat_id {
            for rid in &removed_ids {
                self.thread_messages.remove(&(cid, rid.clone()));
            }
            self.side_chat_server_msg_owners
                .retain(|(c, _), owner| !(*c == cid && removed_ids.iter().any(|r| r == owner)));
            if self.thread_tabs.is_empty() {
                self.chat_thread_tabs.remove(&cid);
            } else {
                self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
            }
        }
        self.thread_tab_menu_id = None;
        if let Some(ref cur) = self.active_thread_id {
            if !self.thread_tabs.iter().any(|(tid, _)| tid == cur) {
                let next_tid = self.thread_tabs.first().map(|(tid, _)| tid.clone());
                self.select_thread_with_messages(next_tid);
            }
        }
        removed
    }

    /// Deletes all side-thread tabs positioned to the right of `thread_id`.
    pub fn remove_thread_tabs_to_right(&mut self, thread_id: &str) -> usize {
        let Some(pos) = self
            .thread_tabs
            .iter()
            .position(|(tid, _)| tid == thread_id)
        else {
            return 0;
        };
        let keep_len = pos + 1;
        let removed_ids: Vec<String> = self
            .thread_tabs
            .iter()
            .skip(keep_len)
            .map(|(tid, _)| tid.clone())
            .collect();
        let removed = self.thread_tabs.len().saturating_sub(keep_len);
        self.thread_tabs.truncate(keep_len);
        if let Some(cid) = self.active_chat_id {
            for rid in &removed_ids {
                self.thread_messages.remove(&(cid, rid.clone()));
            }
            self.side_chat_server_msg_owners
                .retain(|(c, _), owner| !(*c == cid && removed_ids.iter().any(|r| r == owner)));
            if self.thread_tabs.is_empty() {
                self.chat_thread_tabs.remove(&cid);
            } else {
                self.chat_thread_tabs.insert(cid, self.thread_tabs.clone());
            }
        }
        self.thread_tab_menu_id = None;
        if let Some(ref cur) = self.active_thread_id {
            if !self.thread_tabs.iter().any(|(tid, _)| tid == cur) {
                self.select_thread_with_messages(Some(thread_id.to_string()));
            }
        }
        removed
    }

    pub fn take_stage_action(&mut self) -> Option<StageAction> {
        self.pending_stage_action.take()
    }

    pub fn dismiss_toast_banner(&mut self) {
        self.toast_banner = None;
        self.toast_banner_gen = self.toast_banner_gen.wrapping_add(1);
    }

    pub fn show_toast_banner(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast_banner_with_duration(
            message,
            Duration::from_millis(STAGE_TOAST_BANNER_DURATION_MS),
            cx,
        );
    }

    pub fn show_toast_banner_with_duration(
        &mut self,
        message: impl Into<String>,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        self.toast_banner = Some(message.into());
        self.toast_banner_gen = self.toast_banner_gen.wrapping_add(1);
        let generation = self.toast_banner_gen;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor().timer(duration).await;
            let _ = weak.update(app, |this, cx| {
                if this.toast_banner_gen == generation {
                    this.toast_banner = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn on_agent_floor_changed(
        &mut self,
        chat_id: u64,
        current_speaker: Option<String>,
        queued_count: usize,
        loop_hops: u32,
        now_ms: i64,
    ) {
        let entry = self.room_agent_states.entry(chat_id).or_default();
        entry.apply_floor_changed(current_speaker, queued_count, loop_hops, now_ms);
    }

    pub fn on_agent_handoff(
        &mut self,
        chat_id: u64,
        from_agent: String,
        to_agent: String,
        hop: u32,
        max_hops: u32,
        now_ms: i64,
    ) {
        let entry = self.room_agent_states.entry(chat_id).or_default();
        entry.apply_handoff(from_agent, to_agent, hop, max_hops, now_ms);
    }

    pub fn on_agent_workspace_updated(
        &mut self,
        chat_id: u64,
        revision: u64,
        key: String,
        now_ms: i64,
    ) {
        let entry = self.room_agent_states.entry(chat_id).or_default();
        entry.apply_workspace_updated(revision, key, now_ms);
    }

    pub fn active_room_agent_state(&self, now_ms: i64) -> Option<&RoomAgentLiveState> {
        let cid = self.active_chat_id?;
        self.room_agent_states
            .get(&cid)
            .filter(|st| st.is_active(now_ms))
    }

    /// Resolves which single thinking indicator (if any) should be rendered in the transcript.
    /// Guarantees `stage-sand-activity-line` and `stage-bot-thinking-indicator` never render together.
    pub fn resolve_thinking_presentation(&self, now_ms: i64) -> StageThinkingPresentation {
        let has_bot_activity = (self.is_bot_chat || self.is_group_chat)
            && !self.bot_activity_state.is_empty()
            && !self.bot_activity_state.eq_ignore_ascii_case("idle");
        let has_room_live = self.active_room_agent_state(now_ms).is_some();

        match (has_room_live, has_bot_activity) {
            (true, _) if self.is_group_chat => StageThinkingPresentation::RoomFloor,
            (_, true) => StageThinkingPresentation::BotActivity,
            (true, false) => StageThinkingPresentation::RoomFloor,
            (false, false) => StageThinkingPresentation::None,
        }
    }

    /// Resolves a raw `AgentFloorChanged.current_speaker` string (such as legacy `"bot_600001"` or
    /// an internal `agent_id`) into a human-readable display name.
    pub fn resolve_floor_speaker_label(&self, raw: Option<&str>) -> String {
        let is_zh = self.lang_id.starts_with("zh");
        let default_label = || {
            if is_zh {
                "AI 智能体".to_string()
            } else {
                "AI Agent".to_string()
            }
        };
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return default_label();
        };
        if let Some(ref fab) = self.active_fabushi_bot {
            let matches_raw_id = trimmed
                .strip_prefix("bot_")
                .and_then(|s| s.parse::<i64>().ok())
                .is_some_and(|id| id == fab.bot_user_id);
            let matches_agent_key = trimmed.eq_ignore_ascii_case(&fab.agent_id)
                || trimmed.eq_ignore_ascii_case(&fab.username);
            if matches_raw_id || matches_agent_key {
                let dn = fab.display_name.trim();
                if !dn.is_empty() {
                    return dn.to_string();
                }
            }
        }
        // Fallback for older servers sending raw `bot_<id>` in a 1:1 bot chat
        if !self.is_group_chat
            && trimmed
                .strip_prefix("bot_")
                .and_then(|s| s.parse::<i64>().ok())
                .is_some()
        {
            let title = self.chat_title.trim();
            if !title.is_empty() {
                return title.to_string();
            }
        }
        trimmed.to_string()
    }

    /// Formats the active bot activity status label (`tool` / `writing` / `thinking`) for UI display.
    pub fn format_bot_activity_label(&self) -> String {
        let is_zh = self.lang_id.starts_with("zh");
        match self.bot_activity_state.as_str() {
            "tool" => self
                .bot_activity_detail
                .as_deref()
                .map(|t| {
                    let pretty = crate::components::bots::bot_attach_web_view::format_miniapp_tool_display_label(t, None);
                    if is_zh {
                        format!("正在使用 {pretty}…")
                    } else {
                        format!("Using {pretty}…")
                    }
                })
                .unwrap_or_else(|| {
                    if is_zh {
                        "正在执行工具…".to_string()
                    } else {
                        "Running tool…".to_string()
                    }
                }),
            "writing" => self.bot_activity_detail.clone().unwrap_or_else(|| {
                if is_zh {
                    "正在回复…".to_string()
                } else {
                    "Writing…".to_string()
                }
            }),
            "sleeping" | "waiting" => self.bot_activity_detail.clone().unwrap_or_else(|| {
                if is_zh {
                    "后台等待自动唤醒…".to_string()
                } else {
                    "Sleeping · waiting for wakeup…".to_string()
                }
            }),
            _ => self.bot_activity_detail.clone().unwrap_or_else(|| {
                if is_zh {
                    "正在思考…".to_string()
                } else {
                    "Thinking…".to_string()
                }
            }),
        }
    }

    pub fn sync_pending_tool_approvals(&mut self, requests: Vec<PendingToolApproval>) {
        self.permission_dock.palette = self.palette;
        self.permission_dock.language_id = self.lang_id.clone();
        self.permission_dock.sync_requests(requests);
    }

    pub fn push_pending_tool_approval(&mut self, req: PendingToolApproval) {
        self.permission_dock.palette = self.palette;
        self.permission_dock.language_id = self.lang_id.clone();
        self.permission_dock.push_request(req);
    }

    pub fn set_group_member_tiles(&mut self, tiles: Vec<(String, u32)>) {
        self.group_member_tiles = tiles;
    }

    pub fn set_peer_user_id(&mut self, peer_user_id: Option<u64>) {
        self.peer_user_id = peer_user_id.filter(|&id| id > 0);
    }

    pub fn set_group_member_briefs(&mut self, briefs: Vec<ChannelAgentBrief>) {
        self.group_member_briefs = briefs;
    }

    pub fn set_group_header_members(
        &mut self,
        members: Vec<crate::components::avatar::GroupHeaderMemberInfo>,
    ) {
        self.group_header_members = members;
    }

    pub fn set_bot_hues_map(&mut self, map: HashMap<u64, String>) {
        self.bot_hues_by_user_id = map;
    }

    pub fn set_bot_avatar_specs_map(&mut self, map: HashMap<u64, (String, String, String)>) {
        self.bot_avatar_specs_by_user_id = map;
    }

    pub fn set_model_picker_state(
        &mut self,
        active_model: String,
        effort: String,
        models: Vec<String>,
    ) {
        self.active_model_label = active_model;
        self.active_thinking_effort = effort;
        self.available_models = models;
        if !self.available_models.is_empty() || !self.active_model_label.trim().is_empty() {
            self.model_catalog_synced = true;
            self.model_needs_provider_selection = false;
            self.provider_connected = true;
        }
    }

    /// Synchronizes the header model picker with live Settings AI provider catalog and active bot settings.
    pub fn sync_model_picker_context(
        &mut self,
        catalog: &crate::views::drawer::InspectorAiModelCatalog,
        bot_override_model: Option<String>,
        thinking_effort: String,
        can_override_bot_model: bool,
        can_edit_thinking_effort: bool,
    ) {
        let cleaned_override = bot_override_model
            .map(|m| m.trim().to_string())
            .filter(|m| !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(m));
        self.active_provider_name = catalog.active_provider_name.clone();
        self.settings_default_model = catalog.active_model.clone();
        self.available_models = catalog.selectable_models();
        self.model_catalog_synced = catalog.synced;
        self.model_needs_provider_selection = catalog.needs_provider_selection;
        self.bot_override_model = cleaned_override.clone();
        self.can_override_bot_model = can_override_bot_model;
        self.can_edit_thinking_effort = can_edit_thinking_effort;
        self.active_thinking_effort = thinking_effort;

        self.provider_connected = if !catalog.synced {
            true
        } else {
            !catalog.needs_provider_selection
                && (!catalog.active_model.is_empty() || !self.available_models.is_empty())
        };

        self.active_model_label = if let Some(ov) = cleaned_override {
            ov
        } else if !catalog.needs_provider_selection && !catalog.active_model.is_empty() {
            catalog.active_model.clone()
        } else if !catalog.needs_provider_selection {
            self.available_models.first().cloned().unwrap_or_default()
        } else {
            String::new()
        };
    }

    /// Clears all Settings/bot model picker state on logout or account switch.
    pub fn clear_model_picker_state(&mut self) {
        self.model_picker_open = false;
        self.model_picker =
            crate::components::openbot_model_picker::OpenBotModelPickerState::default();
        self.active_model_label.clear();
        self.active_thinking_effort.clear();
        self.available_models.clear();
        self.active_provider_name.clear();
        self.settings_default_model.clear();
        self.bot_override_model = None;
        self.model_catalog_synced = false;
        self.model_needs_provider_selection = false;
        self.can_override_bot_model = false;
        self.can_edit_thinking_effort = false;
        self.provider_connected = true;
        self.pending_model_badge = None;
    }

    /// Synchronizes live Settings/Magpie providers & subscriptions into the header OpenBot model picker.
    pub fn sync_magpie_model_catalog(
        &mut self,
        state: &fabushi_client::net::hermes_client::MagpieStateDto,
        server_subs: &[crate::views::settings::sections::settings_ai_providers::SubscriptionAccountDto],
        local_subs: &[crate::views::settings::sections::settings_ai_providers::SubscriptionAccountDto],
        detected_coding: &[fabushi_proto::DetectedCodingProvider],
    ) {
        let effective_model = (!self.active_model_label.trim().is_empty())
            .then_some(self.active_model_label.trim())
            .or_else(|| {
                let m = state.active_model.trim();
                (!m.is_empty()
                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(m))
                .then_some(m)
            });
        self.model_picker.sync_from_magpie(
            state,
            server_subs,
            local_subs,
            detected_coding,
            effective_model,
        );
    }

    /// Synchronizes active browser re-login and force-refresh progress into the OpenBot model picker.
    pub fn sync_provider_recovery_progress(
        &mut self,
        reauth_provider_id: Option<String>,
        refreshing_provider_ids: Vec<String>,
    ) {
        self.model_picker
            .sync_recovery_progress(reauth_provider_id, refreshing_provider_ids);
    }

    pub fn set_live_agent_steps(&mut self, steps: Vec<AgentStepEntry>) {
        self.live_agent_steps = steps;
    }

    pub fn attach_steps_to_message(&mut self, msg_id: u64, steps: Vec<AgentStepEntry>) {
        if steps.is_empty() {
            self.message_agent_steps.remove(&msg_id);
        } else {
            self.message_agent_steps.insert(msg_id, steps);
        }
        self.invalidate_message_row_height(msg_id);
    }

    pub fn attach_trace_to_message(
        &mut self,
        msg_id: u64,
        trace: TraceWaterfallState,
        duration_ms: u64,
    ) {
        if duration_ms > 0 {
            self.message_turn_durations_ms.insert(msg_id, duration_ms);
        }
        self.message_turn_traces.insert(msg_id, trace);
        self.invalidate_message_row_height(msg_id);
    }

    pub(crate) fn invalidate_message_row_height(&mut self, msg_id: u64) {
        self.row_heights_probe.borrow_mut().remove(&msg_id);
        self.row_height_cache.measured_heights.remove(&msg_id);
        if let Some(pos) = self.messages.iter().rposition(|m| m.id == msg_id) {
            self.row_height_cache
                .update_row_height_for_index(&self.messages, pos);
            if self.is_anchored_to_bottom {
                self.scroll_to_bottom();
            }
        }
    }

    /// Opens the interactive OpenBot `追踪` (`TraceWaterfallDialog`) modal for `msg_id`.
    /// Falls back to synthesizing a waterfall from `message_agent_steps` if only steps exist.
    pub fn open_turn_trace_modal(&mut self, msg_id: u64) -> bool {
        let trace_opt = self.message_turn_traces.get(&msg_id).cloned().or_else(|| {
            let steps = self.message_agent_steps.get(&msg_id)?;
            if steps.is_empty() {
                return None;
            }
            let mut cursor_ms = 0u64;
            let mut spans = Vec::with_capacity(steps.len());
            let mut llm_calls = 0usize;
            let mut tool_calls = 0usize;
            let mut error_count = 0usize;
            for (idx, step) in steps.iter().enumerate() {
                let dur = step.duration_ms.unwrap_or(250).max(10);
                let (kind, icon) = match step.kind {
                    AgentStepKind::Thinking => {
                        llm_calls += 1;
                        (TraceSpanKind::Model, TraceSpanIcon::Thinking)
                    }
                    AgentStepKind::Progress => {
                        tool_calls += 1;
                        (TraceSpanKind::Tool, TraceSpanIcon::Command)
                    }
                    AgentStepKind::Memory | AgentStepKind::MemorySummary => {
                        tool_calls += 1;
                        (TraceSpanKind::Tool, TraceSpanIcon::Read)
                    }
                };
                if step.failed {
                    error_count += 1;
                }
                spans.push(TraceSpanItem {
                    id: step.id.clone(),
                    parent_id: None,
                    depth: 0,
                    kind,
                    icon,
                    label: step.label.clone(),
                    detail: step.stderr.clone().or_else(|| step.detail.clone()),
                    start_ms: cursor_ms,
                    end_ms: cursor_ms.saturating_add(dur),
                    hue_band: (kind.default_hue_band() + idx) % TRACE_HUE_BANDS.len(),
                    failed: step.failed,
                    tokens: None,
                    cached_input: None,
                    cost_usd: None,
                    collapsed: false,
                });
                cursor_ms = cursor_ms.saturating_add(dur);
            }
            let agent_name = self
                .messages
                .iter()
                .find(|m| m.id == msg_id)
                .map(|m| m.sender_name.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.chat_title.clone());
            Some(TraceWaterfallState {
                open: true,
                title: agent_name.clone(),
                agent_name,
                spans,
                llm_calls,
                tool_calls,
                error_count,
                total_duration_ms_override: self.message_turn_durations_ms.get(&msg_id).copied(),
                ..TraceWaterfallState::default()
            })
        });
        if let Some(mut trace) = trace_opt {
            trace.open = true;
            trace.playing = false;
            trace.replay_cursor_ms = 0;
            self.active_trace_modal = Some(trace);
            self.trace_modal_search_focused = false;
            self.trace_modal_replay_gen = self.trace_modal_replay_gen.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn close_turn_trace_modal(&mut self) -> bool {
        if self.active_trace_modal.is_some() {
            self.active_trace_modal = None;
            self.trace_modal_search_focused = false;
            self.trace_modal_replay_gen = self.trace_modal_replay_gen.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn toggle_plan_card(&mut self, msg_id: u64) -> bool {
        let mut toggled = false;
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
            if let MessageContent::AgentPlanCard(ref mut plan) = m.content {
                plan.collapsed = !plan.collapsed;
                toggled = true;
            }
        }
        if let Some(cid) = self.active_chat_id {
            let backing = if let Some(ref tid) = self.active_thread_id {
                self.thread_messages.get_mut(&(cid, tid.clone()))
            } else {
                self.chat_histories.get_mut(&cid)
            };
            if let Some(hist) = backing {
                if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                    if let MessageContent::AgentPlanCard(ref mut plan) = m.content {
                        plan.collapsed = !plan.collapsed;
                    }
                }
            }
        }
        if toggled {
            self.row_height_cache.mark_dirty();
            self.row_height_cache.rebuild_prefix_sums(&self.messages);
        }
        toggled
    }

    /// Collapses all `AgentPlanCard` entries in `(chat_id, thread_id)` (optionally excluding
    /// `except_msg_id`), returning the list of message IDs whose collapsed state transitioned to `true`.
    pub fn collapse_agent_plan_cards_in_thread_returning_ids(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        except_msg_id: Option<u64>,
    ) -> Vec<u64> {
        let mut changed_active = false;
        let mut collapsed_ids: Vec<u64> = Vec::new();
        let mut collapse_list = |list: &mut Vec<MessageItemModel>| -> bool {
            let mut hit = false;
            for msg in list.iter_mut() {
                if except_msg_id == Some(msg.id) {
                    continue;
                }
                if let MessageContent::AgentPlanCard(ref mut plan) = msg.content {
                    if !plan.collapsed {
                        plan.collapsed = true;
                        hit = true;
                        if !collapsed_ids.contains(&msg.id) {
                            collapsed_ids.push(msg.id);
                        }
                    }
                }
            }
            hit
        };
        if self.is_viewing_thread(chat_id, thread_id) && collapse_list(&mut self.messages) {
            changed_active = true;
        }
        let backing = match thread_id {
            Some(tid) => self.thread_messages.get_mut(&(chat_id, tid.to_string())),
            None => self.chat_histories.get_mut(&chat_id),
        };
        if let Some(hist) = backing {
            let _ = collapse_list(hist);
        }
        if changed_active {
            self.row_height_cache.mark_dirty();
            self.row_height_cache.rebuild_prefix_sums(&self.messages);
        }
        collapsed_ids
    }

    /// Collapses all `AgentPlanCard` entries in `chat_id`'s Main Chat (optionally excluding `except_msg_id`),
    /// returning the list of message IDs whose collapsed state transitioned to `true`.
    pub fn collapse_agent_plan_cards_returning_ids(
        &mut self,
        chat_id: u64,
        except_msg_id: Option<u64>,
    ) -> Vec<u64> {
        self.collapse_agent_plan_cards_in_thread_returning_ids(chat_id, None, except_msg_id)
    }

    /// Collapses all `AgentPlanCard` entries in `chat_id`'s Main Chat (optionally excluding `except_msg_id`),
    /// returning `true` if any card's collapsed state changed.
    pub fn collapse_agent_plan_cards(&mut self, chat_id: u64, except_msg_id: Option<u64>) -> bool {
        !self
            .collapse_agent_plan_cards_returning_ids(chat_id, except_msg_id)
            .is_empty()
    }

    /// Finds the most recent still-active (containing at least one non-`Completed` step)
    /// `AgentPlanCard` from `sender_id` near the tail of `(chat_id, thread_id)`.
    pub fn find_recent_active_plan_card_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        sender_id: u64,
    ) -> Option<u64> {
        let list: &[MessageItemModel] = if self.is_viewing_thread(chat_id, thread_id) {
            &self.messages
        } else {
            match thread_id {
                Some(tid) => self.thread_messages.get(&(chat_id, tid.to_string()))?.as_slice(),
                None => self.chat_histories.get(&chat_id)?.as_slice(),
            }
        };
        list.iter().rev().take(12).find_map(|msg| {
            if msg.sender_id != sender_id {
                return None;
            }
            if let MessageContent::AgentPlanCard(ref plan) = msg.content {
                let has_incomplete = !plan.steps.is_empty()
                    && plan
                        .steps
                        .iter()
                        .any(|s| s.status != AgentPlanStepStatus::Completed);
                if has_incomplete {
                    return Some(msg.id);
                }
            }
            None
        })
    }

    /// Finds the most recent still-active `AgentPlanCard` from `sender_id` in Main Chat.
    pub fn find_recent_active_plan_card(&self, chat_id: u64, sender_id: u64) -> Option<u64> {
        self.find_recent_active_plan_card_in_thread(chat_id, None, sender_id)
    }

    /// Inserts or updates a live collapsible OpenBot `任务 done/total` card in-place for a turn
    /// scoped strictly to `(chat_id, thread_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_agent_plan_card_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        mut plan: AgentPlanCardModel,
    ) {
        let preserve_collapsed =
            |list: &mut Vec<MessageItemModel>, new_plan: &mut AgentPlanCardModel| -> bool {
                if let Some(existing) = list.iter_mut().find(|m| m.id == msg_id) {
                    if let MessageContent::AgentPlanCard(ref old_plan) = existing.content {
                        new_plan.collapsed = old_plan.collapsed;
                        if !old_plan.plan_id.is_empty() {
                            new_plan.plan_id = old_plan.plan_id.clone();
                        }
                    }
                    existing.content = MessageContent::AgentPlanCard(new_plan.clone());
                    true
                } else {
                    false
                }
            };
        let make_model = |p: AgentPlanCardModel| MessageItemModel {
            id: msg_id,
            sender_id,
            sender_name: sender_name.to_string(),
            avatar_initials: avatar_initials.to_string(),
            avatar_color,
            direction: MessageDirection::Incoming,
            timestamp: timestamp.to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::AgentPlanCard(p),
            bot_keyboard: None,
            is_pinned: false,
        };
        if self.is_viewing_thread(chat_id, thread_id) {
            if !preserve_collapsed(&mut self.messages, &mut plan) {
                let _ = self.collapse_agent_plan_cards_in_thread_returning_ids(
                    chat_id,
                    thread_id,
                    Some(msg_id),
                );
                self.add_message(make_model(plan.clone()));
            } else {
                let hist = match thread_id {
                    Some(tid) => self
                        .thread_messages
                        .entry((chat_id, tid.to_string()))
                        .or_default(),
                    None => self.chat_histories.entry(chat_id).or_default(),
                };
                let mut hist_plan = plan;
                if !preserve_collapsed(hist, &mut hist_plan) {
                    hist.push(make_model(hist_plan));
                }
                self.row_height_cache.mark_dirty();
                self.row_height_cache.rebuild_prefix_sums(&self.messages);
                if self.is_anchored_to_bottom {
                    self.scroll_to_bottom();
                }
            }
        } else {
            let hist = match thread_id {
                Some(tid) => self
                    .thread_messages
                    .entry((chat_id, tid.to_string()))
                    .or_default(),
                None => self.chat_histories.entry(chat_id).or_default(),
            };
            if !preserve_collapsed(hist, &mut plan) {
                for m in hist.iter_mut() {
                    if let MessageContent::AgentPlanCard(ref mut old) = m.content {
                        old.collapsed = true;
                    }
                }
                hist.push(make_model(plan));
            }
        }
    }

    /// Inserts or updates a live collapsible OpenBot `任务 done/total` card in-place for Main Chat.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_agent_plan_card(
        &mut self,
        chat_id: u64,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        plan: AgentPlanCardModel,
    ) {
        self.upsert_agent_plan_card_in_thread(
            chat_id,
            None,
            msg_id,
            sender_id,
            sender_name,
            avatar_initials,
            avatar_color,
            timestamp,
            plan,
        );
    }

    /// Inserts or updates a streaming incoming bot text bubble in-place inside `(chat_id, thread_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_streaming_bot_message_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        text: String,
    ) {
        self.upsert_bot_message_internal(
            chat_id,
            thread_id,
            msg_id,
            sender_id,
            sender_name,
            avatar_initials,
            avatar_color,
            timestamp,
            text,
            true,
        );
    }

    /// Inserts or updates a streaming incoming bot text bubble in-place in Main Chat.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_streaming_bot_message(
        &mut self,
        chat_id: u64,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        text: String,
    ) {
        self.upsert_streaming_bot_message_in_thread(
            chat_id,
            None,
            msg_id,
            sender_id,
            sender_name,
            avatar_initials,
            avatar_color,
            timestamp,
            text,
        );
    }

    /// Commits the complete, authoritative final text for a bot bubble (`Commentary` or
    /// `Done`) strictly inside `(chat_id, thread_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_streaming_bot_message_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        text: String,
    ) {
        self.upsert_bot_message_internal(
            chat_id,
            thread_id,
            msg_id,
            sender_id,
            sender_name,
            avatar_initials,
            avatar_color,
            timestamp,
            text,
            false,
        );
    }

    /// Commits the complete, authoritative final text for a bot bubble (`Commentary` or
    /// `Done`) in Main Chat.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_streaming_bot_message(
        &mut self,
        chat_id: u64,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        text: String,
    ) {
        self.finalize_streaming_bot_message_in_thread(
            chat_id,
            None,
            msg_id,
            sender_id,
            sender_name,
            avatar_initials,
            avatar_color,
            timestamp,
            text,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_bot_message_internal(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        msg_id: u64,
        sender_id: u64,
        sender_name: &str,
        avatar_initials: &str,
        avatar_color: u32,
        timestamp: &str,
        text: String,
        is_streaming: bool,
    ) {
        if thread_id.is_none() && msg_id >= 1_000_000_000_000 {
            self.pending_local_bot_nonces.insert(msg_id);
        }
        let viewing_target = self.is_viewing_thread(chat_id, thread_id);
        let msg_key = format!("chat:{chat_id}:msg:{msg_id}");
        if is_streaming {
            if viewing_target && !self.reduced_motion {
                if self.streaming_reveal_target == Some((chat_id, msg_id)) {
                    if let Some(delta) = text.strip_prefix(self.line_reveal.full_text()) {
                        if !delta.is_empty() {
                            self.line_reveal.push_delta(delta, None);
                            if !self.streaming_reveal_ticker_active {
                                let _ = self.line_reveal.tick(16.0);
                            }
                        }
                    } else {
                        self.line_reveal.start_message(msg_key, &text, false);
                        let _ = self.line_reveal.tick(16.0);
                    }
                } else {
                    self.line_reveal.start_message(msg_key, &text, false);
                    self.streaming_reveal_target = Some((chat_id, msg_id));
                    let _ = self.line_reveal.tick(16.0);
                }
                if !self.line_reveal.needs_animation_frame() {
                    self.streaming_reveal_target = None;
                }
            } else if self.streaming_reveal_target == Some((chat_id, msg_id)) {
                self.streaming_reveal_target = None;
                self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
                self.streaming_reveal_ticker_active = false;
            }
        } else {
            self.line_reveal.mark_seen(&msg_key);
            if self.streaming_reveal_target == Some((chat_id, msg_id))
                || (viewing_target
                    && self
                        .streaming_reveal_target
                        .is_some_and(|(cid, _)| cid == chat_id))
            {
                self.line_reveal.start_message(msg_key, &text, true);
                self.streaming_reveal_target = None;
                self.streaming_reveal_tick_gen = self.streaming_reveal_tick_gen.wrapping_add(1);
                self.streaming_reveal_ticker_active = false;
            }
        }

        let make_model = |t: String| MessageItemModel {
            id: msg_id,
            sender_id,
            sender_name: sender_name.to_string(),
            avatar_initials: avatar_initials.to_string(),
            avatar_color,
            direction: MessageDirection::Incoming,
            timestamp: timestamp.to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: t,
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        let meta = self.message_meta.entry(msg_id).or_default();
        if meta.timestamp_unix <= 0 {
            meta.timestamp_unix = chrono::Utc::now().timestamp();
        }
        // Always update the authoritative backing timeline for `(chat_id, thread_id)`.
        {
            let backing = match thread_id {
                Some(tid) => self
                    .thread_messages
                    .entry((chat_id, tid.to_string()))
                    .or_default(),
                None => self.chat_histories.entry(chat_id).or_default(),
            };
            if let Some(bm) = backing.iter_mut().rev().find(|m| m.id == msg_id) {
                bm.content = MessageContent::Text {
                    text: text.clone(),
                    is_edited: false,
                };
            } else {
                backing.push(make_model(text.clone()));
            }
        }
        // Mirror into the live rendered timeline ONLY when the user is viewing this exact thread.
        if viewing_target {
            if let Some(pos) = self.messages.iter().rposition(|m| m.id == msg_id) {
                self.messages[pos].content = MessageContent::Text {
                    text,
                    is_edited: false,
                };
                self.row_heights_probe.borrow_mut().remove(&msg_id);
                self.row_height_cache
                    .update_row_height_for_index(&self.messages, pos);
                let screens_from_bottom = self.current_screens_from_bottom();
                let effect = self.follow_machine.step(FollowEvent::ContentAppended {
                    screens_from_bottom,
                });
                if matches!(effect, FollowEffect::ScrollToBottom) && self.is_anchored_to_bottom {
                    self.scroll_to_bottom();
                }
            } else {
                let was_at_bottom = self.is_at_bottom();
                self.is_loading_history = false;
                self.messages.push(make_model(text));
                self.row_height_cache.mark_dirty();
                if was_at_bottom {
                    self.unread_anchor_msg_id = None;
                    self.scroll_to_bottom();
                } else {
                    if self.unread_anchor_msg_id.is_none() {
                        self.unread_anchor_msg_id = Some(msg_id);
                    }
                    self.unread_incoming_count += 1;
                }
            }
        }
    }

    /// Starts a lightweight 1-second GPUI timer that refreshes the live elapsed clock (`0:01`, `1:23`)
    /// while `bot_activity_state` is active, and stops automatically once the bot returns to `"idle"`.
    pub fn start_bot_activity_ticker(&mut self, cx: &mut Context<Self>) {
        self.bot_activity_tick_gen = self.bot_activity_tick_gen.wrapping_add(1);
        let tick_gen = self.bot_activity_tick_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let keep_going = weak
                    .update(app, |this, cx| {
                        if this.bot_activity_tick_gen != tick_gen
                            || this.bot_activity_state == "idle"
                            || this.bot_activity_started_at_ms.is_none()
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Updates OpenBot-aligned context utilization state for `chat_id`, syncing active view state.
    pub fn set_context_usage_for_chat(
        &mut self,
        chat_id: u64,
        usage: Option<crate::views::openbot::ContextUsageViewModel>,
    ) {
        if let Some(u) = usage {
            self.context_usage_by_chat.insert(chat_id, u.clone());
            if self.active_chat_id == Some(chat_id) {
                self.context_usage = Some(u);
            }
        } else {
            self.context_usage_by_chat.remove(&chat_id);
            if self.active_chat_id == Some(chat_id) {
                self.context_usage = None;
                self.context_popover_open = false;
            }
        }
    }

    /// Applies a live compaction status snapshot (`running`, `completed`, `failed`) to `chat_id`.
    pub fn apply_compaction_snapshot_for_chat(
        &mut self,
        chat_id: u64,
        snap: &fabushi_agent::ContextCompactionSnapshot,
    ) {
        let entry = self.context_usage_by_chat.entry(chat_id).or_default();
        entry.apply_compaction_snapshot(snap);
        if self.active_chat_id == Some(chat_id) {
            self.context_usage = Some(entry.clone());
            if snap.status != fabushi_agent::ContextCompactionStatus::Running {
                self.compaction_tick_gen = self.compaction_tick_gen.wrapping_add(1);
            }
        }
    }

    /// Records a manual compaction refusal/error message inside the context popover for `chat_id`.
    pub fn set_context_manual_error_for_chat(&mut self, chat_id: u64, error: Option<String>) {
        if let Some(entry) = self.context_usage_by_chat.get_mut(&chat_id) {
            entry.manual_error = error.clone();
        }
        if self.active_chat_id == Some(chat_id) {
            if let Some(ref mut active) = self.context_usage {
                active.manual_error = error;
            }
        }
    }

    /// Returns true when the stage is currently displaying `(chat_id, thread_id)`:
    /// - `thread_id == None`: Main Chat (neither a side thread nor an unsent draft side chat),
    /// - `thread_id == Some(tid)`: that exact Side Chat (`!draft_side_chat`).
    pub fn is_viewing_thread(&self, chat_id: u64, thread_id: Option<&str>) -> bool {
        if self.active_chat_id != Some(chat_id) || self.draft_side_chat {
            return false;
        }
        match thread_id {
            Some(tid) => self.active_thread_id.as_deref() == Some(tid),
            None => self.active_thread_id.is_none(),
        }
    }

    /// Returns true when the stage is currently displaying `chat_id`'s main transcript
    /// (as opposed to another chat, a side thread, or an unsent draft side chat).
    pub fn is_viewing_main_chat(&self, chat_id: u64) -> bool {
        self.is_viewing_thread(chat_id, None)
    }

    /// Returns the last non-local remote message ID currently known for `chat_id` (`0` if none).
    pub fn current_anchor_remote_msg_id(&self, chat_id: u64) -> u64 {
        let list: &[MessageItemModel] = if self.is_viewing_main_chat(chat_id) {
            &self.messages
        } else if let Some(hist) = self.chat_histories.get(&chat_id) {
            hist.as_slice()
        } else {
            &[]
        };
        list.iter()
            .rev()
            .find(|m| !m.is_local_only())
            .map(|m| m.id)
            .unwrap_or(0)
    }

    /// Records `(anchor_remote_msg_id, created_at_ms)` for `local_msg_id` if absent (or upgrades a
    /// zero anchor if `fallback_anchor > 0` when first inserting), returning the active anchor.
    pub fn record_local_message_anchor_if_absent(
        &mut self,
        chat_id: u64,
        local_msg_id: u64,
        fallback_anchor: u64,
        created_at_ms: i64,
    ) -> (u64, i64) {
        if let Some(&existing) = self.local_message_anchors.get(&local_msg_id) {
            return existing;
        }
        let anchor = {
            let live = self.current_anchor_remote_msg_id(chat_id);
            if live > 0 { live } else { fallback_anchor }
        };
        self.local_message_anchors
            .insert(local_msg_id, (anchor, created_at_ms));
        (anchor, created_at_ms)
    }

    /// Inserts a strictly-local message into `(chat_id, thread_id)` (updating `self.messages`
    /// only when that exact thread is currently visible), preventing cross-thread bleeding.
    pub fn insert_local_message_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        model: MessageItemModel,
    ) {
        if thread_id.is_none() {
            self.insert_local_main_chat_message(chat_id, model);
            return;
        }
        let tid = thread_id.unwrap();
        let hist = self
            .thread_messages
            .entry((chat_id, tid.to_string()))
            .or_default();
        if let Some(existing) = hist.iter_mut().find(|m| m.id == model.id) {
            *existing = model.clone();
        } else {
            hist.push(model.clone());
        }
        if self.is_viewing_thread(chat_id, Some(tid)) {
            let was_at_bottom = self.is_at_bottom();
            if let Some(existing) = self.messages.iter_mut().find(|m| m.id == model.id) {
                *existing = model;
            } else {
                self.messages.push(model);
            }
            self.row_height_cache.mark_dirty();
            if was_at_bottom {
                self.scroll_to_bottom();
            }
        }
    }

    /// Inserts a strictly-local main-chat message into `chat_histories[chat_id]` and (when viewing
    /// that chat's main timeline) into `self.messages` without leaking into unrelated side threads.
    pub fn insert_local_main_chat_message(&mut self, chat_id: u64, model: MessageItemModel) {
        if self.is_viewing_main_chat(chat_id) {
            self.add_message(model);
        } else {
            let hist = self.chat_histories.entry(chat_id).or_default();
            if let Some(existing) = hist.iter_mut().find(|m| m.id == model.id) {
                *existing = model;
            } else {
                hist.push(model);
            }
        }
    }

    /// Finds a message by `msg_id` in `chat_id` (preferring live `self.messages` when viewing main chat).
    pub fn find_message_in_chat(&self, chat_id: u64, msg_id: u64) -> Option<MessageItemModel> {
        if self.is_viewing_main_chat(chat_id) {
            if let Some(m) = self.messages.iter().find(|m| m.id == msg_id) {
                return Some(m.clone());
            }
        }
        self.chat_histories
            .get(&chat_id)
            .and_then(|list| list.iter().find(|m| m.id == msg_id))
            .cloned()
    }

    /// Finds a `LocalBotAssistCard` message by `card_id`, returning `(chat_id, MessageItemModel)`.
    pub fn find_bot_assist_card_message(
        &self,
        chat_id_opt: Option<u64>,
        card_id: &str,
    ) -> Option<(u64, MessageItemModel)> {
        self.find_bot_assist_card_message_with_thread(chat_id_opt, card_id)
            .map(|(cid, _, model)| (cid, model))
    }

    /// Finds a `LocalBotAssistCard` message by `card_id` across active messages, `chat_histories`,
    /// and Side Chat `thread_messages`, returning `(chat_id, thread_id, MessageItemModel)`.
    pub fn find_bot_assist_card_message_with_thread(
        &self,
        chat_id_opt: Option<u64>,
        card_id: &str,
    ) -> Option<(u64, Option<String>, MessageItemModel)> {
        let matches_card = |m: &MessageItemModel| {
            matches!(
                &m.content,
                MessageContent::LocalBotAssistCard(c) if c.card_id() == card_id
            )
        };
        if let Some(cid) = chat_id_opt {
            if self.active_chat_id == Some(cid) && !self.draft_side_chat {
                if let Some(m) = self.messages.iter().find(|m| matches_card(m)) {
                    return Some((cid, self.active_thread_id.clone(), m.clone()));
                }
            }
            if let Some(m) = self
                .chat_histories
                .get(&cid)
                .and_then(|list| list.iter().find(|m| matches_card(m)))
            {
                return Some((cid, None, m.clone()));
            }
            for ((t_cid, tid), list) in &self.thread_messages {
                if *t_cid == cid {
                    if let Some(m) = list.iter().find(|m| matches_card(m)) {
                        return Some((cid, Some(tid.clone()), m.clone()));
                    }
                }
            }
        }
        if let Some(active_cid) = self.active_chat_id {
            if !self.draft_side_chat {
                if let Some(m) = self.messages.iter().find(|m| matches_card(m)) {
                    return Some((active_cid, self.active_thread_id.clone(), m.clone()));
                }
            }
        }
        for (&cid, list) in &self.chat_histories {
            if let Some(m) = list.iter().find(|m| matches_card(m)) {
                return Some((cid, None, m.clone()));
            }
        }
        for ((cid, tid), list) in &self.thread_messages {
            if let Some(m) = list.iter().find(|m| matches_card(m)) {
                return Some((*cid, Some(tid.clone()), m.clone()));
            }
        }
        None
    }

    /// Returns all `(chat_id, MessageItemModel)` `ConnectorAction` cards matching `app_id`.
    pub fn find_connector_card_messages_for_app(
        &self,
        app_id: &str,
    ) -> Vec<(u64, MessageItemModel)> {
        let stripped = app_id
            .trim()
            .strip_prefix("connector:")
            .unwrap_or(app_id.trim());
        let matches_app = |m: &MessageItemModel| {
            matches!(
                &m.content,
                MessageContent::LocalBotAssistCard(card)
                    if matches!(
                        &card.payload,
                        bot_browser::AssistCardPayload::ConnectorAction {
                            app_id: ca,
                            connector_id: cid,
                            ..
                        } if ca.eq_ignore_ascii_case(app_id)
                            || ca.eq_ignore_ascii_case(&format!("connector:{stripped}"))
                            || cid.eq_ignore_ascii_case(stripped)
                    )
            )
        };
        let mut seen: std::collections::HashSet<(u64, u64)> = std::collections::HashSet::new();
        let mut out = Vec::new();
        if let Some(active_cid) = self.active_chat_id {
            if self.active_thread_id.is_none() && !self.draft_side_chat {
                for m in &self.messages {
                    if matches_app(m) && seen.insert((active_cid, m.id)) {
                        out.push((active_cid, m.clone()));
                    }
                }
            }
        }
        for (&cid, list) in &self.chat_histories {
            for m in list {
                if matches_app(m) && seen.insert((cid, m.id)) {
                    out.push((cid, m.clone()));
                }
            }
        }
        out
    }

    /// Marks `BrowserLivePreview` cards loaded from disk at startup so subsequent live browser
    /// turns in the new process allocate fresh `#N` card IDs instead of overwriting prior-run cards.
    pub fn mark_hydrated_browser_cards(&mut self, models: &[MessageItemModel]) {
        for m in models {
            if let MessageContent::LocalBotAssistCard(card) = &m.content {
                if let bot_browser::AssistCardPayload::BrowserLivePreview { card_id, .. } =
                    &card.payload
                {
                    self.hydrated_stale_browser_card_ids.insert(card_id.clone());
                }
            }
        }
    }

    /// Finds the `card_id` of an active (non-terminal: `AwaitingUser` or `TimedOutResumable`)
    /// `BrowserLivePreview` card in `chat_id`'s main timeline for `session_id` created in the
    /// current process, if any.
    pub fn find_active_browser_live_card_id(
        &self,
        chat_id: u64,
        session_id: &str,
    ) -> Option<String> {
        self.find_active_browser_live_card_id_in_thread(chat_id, None, session_id)
    }

    /// Finds the `card_id` of an active (non-terminal: `AwaitingUser` or `TimedOutResumable`)
    /// `BrowserLivePreview` card in `(chat_id, thread_id)` for `session_id` created in the
    /// current process, if any.
    pub fn find_active_browser_live_card_id_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        session_id: &str,
    ) -> Option<String> {
        self.find_pending_browser_live_card_id_inner(chat_id, thread_id, session_id, false, false)
    }

    /// Finds the latest pending (`AwaitingUser` or `TimedOutResumable`) `BrowserLivePreview`
    /// card in `chat_id` (across main chat and side threads) for `session_id`, including cards
    /// hydrated from prior app sessions.
    pub fn find_pending_browser_live_card_id_any(
        &self,
        chat_id: u64,
        session_id: &str,
    ) -> Option<String> {
        self.find_pending_browser_live_card_id_any_in_thread(chat_id, None, session_id)
    }

    /// Finds the latest pending (`AwaitingUser` or `TimedOutResumable`) `BrowserLivePreview`
    /// card in `(chat_id, thread_id)` (falling back to other threads of `chat_id` when none is
    /// found in the preferred timeline) for `session_id`, including hydrated cards.
    pub fn find_pending_browser_live_card_id_any_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        session_id: &str,
    ) -> Option<String> {
        self.find_pending_browser_live_card_id_inner(chat_id, thread_id, session_id, true, true)
    }

    fn find_pending_browser_live_card_id_inner(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        session_id: &str,
        include_hydrated: bool,
        fallback_other_timelines: bool,
    ) -> Option<String> {
        let normalized_tid = thread_id.map(str::trim).filter(|t| !t.is_empty());
        let base_id = format!("browser_live_{session_id}");
        let prefix = format!("{base_id}#");
        let is_active_for_session = |m: &MessageItemModel| -> Option<String> {
            let MessageContent::LocalBotAssistCard(card) = &m.content else {
                return None;
            };
            if card.subagent_card.is_some() {
                return None;
            }
            let bot_browser::AssistCardPayload::BrowserLivePreview {
                card_id,
                session_id: sid,
                status,
                ..
            } = &card.payload
            else {
                return None;
            };
            if !include_hydrated && self.hydrated_stale_browser_card_ids.contains(card_id) {
                return None;
            }
            let belongs = session_id.trim().is_empty()
                || sid == session_id
                || card_id == &base_id
                || card_id.starts_with(&prefix);
            let is_active = matches!(
                status,
                bot_browser::AssistCardStatus::AwaitingUser
                    | bot_browser::AssistCardStatus::TimedOutResumable
            );
            (belongs && is_active).then(|| card_id.clone())
        };
        if self.is_viewing_thread(chat_id, normalized_tid) {
            if let Some(cid) = self.messages.iter().rev().find_map(is_active_for_session) {
                return Some(cid);
            }
        }
        if let Some(tid) = normalized_tid {
            if let Some(cid) = self
                .thread_messages
                .get(&(chat_id, tid.to_string()))
                .and_then(|list| list.iter().rev().find_map(is_active_for_session))
            {
                return Some(cid);
            }
        } else if let Some(cid) = self
            .chat_histories
            .get(&chat_id)
            .and_then(|list| list.iter().rev().find_map(is_active_for_session))
        {
            return Some(cid);
        }
        if fallback_other_timelines {
            if self.active_chat_id == Some(chat_id) && !self.draft_side_chat {
                if let Some(cid) = self.messages.iter().rev().find_map(is_active_for_session) {
                    return Some(cid);
                }
            }
            if let Some(cid) = self
                .chat_histories
                .get(&chat_id)
                .and_then(|list| list.iter().rev().find_map(is_active_for_session))
            {
                return Some(cid);
            }
            for ((t_cid, _), list) in &self.thread_messages {
                if *t_cid == chat_id {
                    if let Some(cid) = list.iter().rev().find_map(is_active_for_session) {
                        return Some(cid);
                    }
                }
            }
        }
        None
    }

    /// Returns the `card_id` to use for a new/active browser takeover card in `chat_id` for `session_id`.
    /// - Reuses any currently active (non-terminal) card for `session_id`.
    /// - Uses `browser_live_{session_id}` when no previous card with that ID exists.
    /// - Allocates a fresh `browser_live_{session_id}#N` when previous takeover card(s) are already
    ///   terminal (`Completed` / `Cancelled` / `Denied` / `Expired`) so historical browser boxes
    ///   are never overwritten in-place.
    pub fn next_browser_live_card_id_for_session(&self, chat_id: u64, session_id: &str) -> String {
        self.next_browser_live_card_id_for_session_in_thread(chat_id, None, session_id)
    }

    /// Thread-scoped variant of `next_browser_live_card_id_for_session` so Side Chat takeovers
    /// reuse their own active card while keeping `card_id`s unique across all timelines of `chat_id`.
    pub fn next_browser_live_card_id_for_session_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
        session_id: &str,
    ) -> String {
        if let Some(active_id) =
            self.find_active_browser_live_card_id_in_thread(chat_id, thread_id, session_id)
        {
            return active_id;
        }
        let base_id = format!("browser_live_{session_id}");
        if !self.has_bot_assist_card_in_chat(chat_id, &base_id) {
            return base_id;
        }
        let mut seq = 2u32;
        loop {
            let candidate = format!("{base_id}#{seq}");
            if !self.has_bot_assist_card_in_chat(chat_id, &candidate) {
                return candidate;
            }
            seq = seq.saturating_add(1);
        }
    }

    /// Inserts or updates an inline OpenBot `ContextCompactionMarker` row strictly inside
    /// `(chat_id, thread_id)`, returning the assigned/updated strictly-local message ID.
    pub fn upsert_context_compaction_marker_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        marker: crate::views::openbot::ContextCompactionMarkerModel,
        timestamp: &str,
    ) -> u64 {
        let is_terminal = marker.status != fabushi_agent::ContextCompactionStatus::Running;
        let existing_id = {
            let find_id = |list: &[MessageItemModel]| {
                list.iter()
                    .rev()
                    .find_map(|m| {
                        matches!(
                            &m.content,
                            MessageContent::ContextCompactionMarker(prev)
                                if prev.compaction_id == marker.compaction_id
                        )
                        .then_some(m.id)
                    })
                    .or_else(|| {
                        if !is_terminal {
                            return None;
                        }
                        list.iter().rev().find_map(|m| {
                            matches!(
                                &m.content,
                                MessageContent::ContextCompactionMarker(prev)
                                    if prev.status
                                        == fabushi_agent::ContextCompactionStatus::Running
                            )
                            .then_some(m.id)
                        })
                    })
            };
            let backing = match thread_id {
                Some(tid) => self.thread_messages.get(&(chat_id, tid.to_string())),
                None => self.chat_histories.get(&chat_id),
            };
            if self.is_viewing_thread(chat_id, thread_id) {
                find_id(&self.messages).or_else(|| backing.and_then(|h| find_id(h)))
            } else {
                backing.and_then(|h| find_id(h))
            }
        };

        let target_id = existing_id.unwrap_or_else(|| {
            let max_in_active = self
                .messages
                .iter()
                .map(|m| m.id)
                .filter(|&id| id >= BOT_ASSIST_LOCAL_MSG_ID_BASE)
                .max();
            let max_in_hist = self
                .chat_histories
                .values()
                .chain(self.thread_messages.values())
                .flat_map(|v| v.iter().map(|m| m.id))
                .filter(|&id| id >= BOT_ASSIST_LOCAL_MSG_ID_BASE)
                .max();
            let max_in_anchors = self
                .local_message_anchors
                .keys()
                .copied()
                .filter(|&id| id >= BOT_ASSIST_LOCAL_MSG_ID_BASE)
                .max();
            max_in_active
                .into_iter()
                .chain(max_in_hist)
                .chain(max_in_anchors)
                .max()
                .map(|m| m.saturating_add(1))
                .unwrap_or(BOT_ASSIST_LOCAL_MSG_ID_BASE + 50_000)
        });

        let update_list = |list: &mut Vec<MessageItemModel>| {
            let matched_idx = list
                .iter()
                .rposition(|m| {
                    m.id == target_id
                        || matches!(
                            &m.content,
                            MessageContent::ContextCompactionMarker(prev)
                                if prev.compaction_id == marker.compaction_id
                        )
                })
                .or_else(|| {
                    if !is_terminal {
                        return None;
                    }
                    list.iter().rposition(|m| {
                        matches!(
                            &m.content,
                            MessageContent::ContextCompactionMarker(prev)
                                if prev.status
                                    == fabushi_agent::ContextCompactionStatus::Running
                        )
                    })
                });
            if let Some(idx) = matched_idx {
                let existing = &mut list[idx];
                existing.id = target_id;
                existing.content = MessageContent::ContextCompactionMarker(marker.clone());
                if !timestamp.trim().is_empty() {
                    existing.timestamp = timestamp.to_string();
                }
            } else {
                list.push(MessageItemModel {
                    id: target_id,
                    sender_id: 0,
                    sender_name: "System".to_string(),
                    avatar_initials: "SY".to_string(),
                    avatar_color: 0x6B7280,
                    direction: MessageDirection::Incoming,
                    timestamp: timestamp.to_string(),
                    delivery_status: DeliveryStatus::Read,
                    reply_to: None,
                    reactions: Vec::new(),
                    content: MessageContent::ContextCompactionMarker(marker.clone()),
                    bot_keyboard: None,
                    is_pinned: false,
                });
            }
            if is_terminal {
                list.retain(|m| {
                    m.id == target_id
                        || !matches!(
                            &m.content,
                            MessageContent::ContextCompactionMarker(prev)
                                if prev.status
                                    == fabushi_agent::ContextCompactionStatus::Running
                        )
                });
            }
        };

        if self.is_viewing_thread(chat_id, thread_id) {
            let was_at_bottom = self.is_anchored_to_bottom || self.is_at_bottom();
            update_list(&mut self.messages);
            self.row_height_cache.rebuild_prefix_sums(&self.messages);
            if was_at_bottom {
                self.scroll_to_bottom();
            }
        }
        let hist = match thread_id {
            Some(tid) => self
                .thread_messages
                .entry((chat_id, tid.to_string()))
                .or_default(),
            None => self.chat_histories.entry(chat_id).or_default(),
        };
        update_list(hist);
        target_id
    }

    /// Inserts or updates an inline OpenBot `ContextCompactionMarker` row in `chat_id`'s Main Chat.
    /// Returns the assigned/updated strictly-local message ID so callers can persist it.
    pub fn upsert_context_compaction_marker(
        &mut self,
        chat_id: u64,
        marker: crate::views::openbot::ContextCompactionMarkerModel,
        timestamp: &str,
    ) -> u64 {
        self.upsert_context_compaction_marker_in_thread(chat_id, None, marker, timestamp)
    }

    /// Removes a provisional inline compaction marker by `compaction_id` strictly within
    /// `(chat_id, thread_id)`. Returns the removed local message IDs.
    pub fn remove_context_compaction_marker_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        compaction_id: &str,
    ) -> Vec<u64> {
        let matches_id = |m: &MessageItemModel| {
            matches!(
                &m.content,
                MessageContent::ContextCompactionMarker(marker)
                    if marker.compaction_id == compaction_id
            )
        };
        let mut removed_ids: Vec<u64> = Vec::new();
        if self.is_viewing_thread(chat_id, thread_id) {
            for m in &self.messages {
                if matches_id(m) && !removed_ids.contains(&m.id) {
                    removed_ids.push(m.id);
                }
            }
            let before = self.messages.len();
            self.messages.retain(|m| !matches_id(m));
            if self.messages.len() != before {
                self.row_height_cache.rebuild_prefix_sums(&self.messages);
            }
        }
        let hist_opt = match thread_id {
            Some(tid) => self.thread_messages.get_mut(&(chat_id, tid.to_string())),
            None => self.chat_histories.get_mut(&chat_id),
        };
        if let Some(hist) = hist_opt {
            for m in hist.iter() {
                if matches_id(m) && !removed_ids.contains(&m.id) {
                    removed_ids.push(m.id);
                }
            }
            hist.retain(|m| !matches_id(m));
        }
        for id in &removed_ids {
            self.local_message_anchors.remove(id);
        }
        removed_ids
    }

    /// Removes a provisional inline compaction marker by `compaction_id` from `chat_id`'s Main Chat.
    /// Returns the removed local message IDs so callers can remove them from persistence.
    pub fn remove_context_compaction_marker(
        &mut self,
        chat_id: u64,
        compaction_id: &str,
    ) -> Vec<u64> {
        self.remove_context_compaction_marker_in_thread(chat_id, None, compaction_id)
    }

    /// Clears all in-memory side-chat tabs, active selection, messages, and server-ID ownership
    /// associated with `chat_id`.
    pub fn clear_side_chats_for_chat(&mut self, chat_id: u64) {
        self.chat_thread_tabs.remove(&chat_id);
        self.chat_active_thread_ids.remove(&chat_id);
        self.thread_messages.retain(|(cid, _), _| *cid != chat_id);
        self.side_chat_server_msg_owners
            .retain(|(cid, _), _| *cid != chat_id);
        if self.active_chat_id == Some(chat_id) {
            let was_in_side = self.active_thread_id.is_some() || self.draft_side_chat;
            self.active_thread_id = None;
            self.draft_side_chat = false;
            self.thread_tabs.clear();
            self.thread_tab_seq = 0;
            self.thread_tab_menu_id = None;
            self.close_side_chats_popover();
            if was_in_side {
                self.messages = self
                    .chat_histories
                    .get(&chat_id)
                    .cloned()
                    .unwrap_or_default();
                self.row_height_cache.rebuild_prefix_sums(&self.messages);
            }
        }
    }

    /// Starts a lightweight 120ms animation ticker while context compaction is running
    /// (animates the spinning ring and climbs OpenBot's estimated progress percentage).
    pub fn start_compaction_ticker(&mut self, cx: &mut Context<Self>) {
        self.compaction_tick_gen = self.compaction_tick_gen.wrapping_add(1);
        let tick_gen = self.compaction_tick_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let keep_going = weak
                    .update(app, |this, cx| {
                        let any_compacting =
                            this.context_usage.as_ref().is_some_and(|u| u.compacting);
                        if this.compaction_tick_gen != tick_gen || !any_compacting {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Handles clicks and replay actions inside the interactive OpenBot `追踪` modal.
    pub fn handle_trace_modal_action(&mut self, action: TraceModalAction, cx: &mut Context<Self>) {
        match action {
            TraceModalAction::Close => {
                self.close_turn_trace_modal();
            }
            TraceModalAction::ToggleRoot => {
                if let Some(ref mut trace) = self.active_trace_modal {
                    trace.root_collapsed = !trace.root_collapsed;
                }
            }
            TraceModalAction::SelectOrToggleSpan(span_id) => {
                if let Some(ref mut trace) = self.active_trace_modal {
                    trace.toggle_span_detail(&span_id);
                }
            }
            TraceModalAction::FocusSearch(focused) => {
                self.trace_modal_search_focused = focused;
            }
            TraceModalAction::ClearSearch => {
                if let Some(ref mut trace) = self.active_trace_modal {
                    trace.search_query.clear();
                }
            }
            TraceModalAction::ResetReplay => {
                self.trace_modal_replay_gen = self.trace_modal_replay_gen.wrapping_add(1);
                if let Some(ref mut trace) = self.active_trace_modal {
                    trace.playing = false;
                    trace.replay_cursor_ms = 0;
                }
            }
            TraceModalAction::CycleSpeed => {
                if let Some(ref mut trace) = self.active_trace_modal {
                    trace.cycle_replay_speed();
                }
            }
            TraceModalAction::TogglePlay => {
                let start_timer = if let Some(ref mut trace) = self.active_trace_modal {
                    if trace.playing {
                        trace.playing = false;
                        false
                    } else {
                        let total = trace.total_duration_ms();
                        if trace.replay_cursor_ms >= total {
                            trace.replay_cursor_ms = 0;
                        }
                        trace.playing = true;
                        true
                    }
                } else {
                    false
                };
                self.trace_modal_replay_gen = self.trace_modal_replay_gen.wrapping_add(1);
                if start_timer {
                    let replay_gen = self.trace_modal_replay_gen;
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let tick_ms = 60u64;
                        loop {
                            app.background_executor()
                                .timer(Duration::from_millis(tick_ms))
                                .await;
                            let keep_going = weak
                                .update(app, |this, cx| {
                                    if this.trace_modal_replay_gen != replay_gen {
                                        return false;
                                    }
                                    let Some(ref mut trace) = this.active_trace_modal else {
                                        return false;
                                    };
                                    if !trace.playing {
                                        return false;
                                    }
                                    let total = trace.total_duration_ms();
                                    // Scale playback so even 5-minute traces finish smoothly at 1x (~8s)
                                    let base_step = ((total as f64 / 8_000.0).max(1.0)
                                        * tick_ms as f64
                                        * trace.replay_speed_multiplier())
                                    .round()
                                    .max(tick_ms as f64)
                                        as u64;
                                    trace.replay_cursor_ms =
                                        trace.replay_cursor_ms.saturating_add(base_step);
                                    if trace.replay_cursor_ms >= total {
                                        trace.replay_cursor_ms = total;
                                        trace.playing = false;
                                        cx.notify();
                                        return false;
                                    }
                                    cx.notify();
                                    true
                                })
                                .unwrap_or(false);
                            if !keep_going {
                                break;
                            }
                        }
                    })
                    .detach();
                }
            }
        }
        cx.notify();
    }

    pub fn close_openbot_popovers(&mut self) -> bool {
        let mut closed = false;
        if self.close_turn_trace_modal() {
            closed = true;
        }
        if self.pinned_popover_open {
            self.pinned_popover_open = false;
            closed = true;
        }
        if self.model_picker_open {
            self.model_picker_open = false;
            self.model_picker.search_focused = false;
            self.model_picker.effort_menu_open = false;
            closed = true;
        }
        if self.context_popover_open {
            self.context_popover_open = false;
            closed = true;
        }
        if self.side_chats_popover_open {
            self.close_side_chats_popover();
            closed = true;
        }
        if self.profile_popover_open {
            self.profile_popover_open = false;
            closed = true;
        }
        if self.more_menu_open || self.ttl_submenu_open {
            self.more_menu_open = false;
            self.ttl_submenu_open = false;
            closed = true;
        }
        if self.search_open {
            self.search_open = false;
            self.search_query.clear();
            self.search_match_ids.clear();
            closed = true;
        }
        closed
    }

    pub fn is_effective_group_chat(&self) -> bool {
        if self.is_group_chat {
            return true;
        }
        if self.is_bot_chat || self.active_fabushi_bot.is_some() || self.is_saved_messages {
            return false;
        }
        self.chat_subtitle.contains("member")
            || self.chat_subtitle.contains("subscriber")
            || self.chat_subtitle == "group"
            || self
                .messages
                .iter()
                .filter(|m| {
                    m.direction == MessageDirection::Incoming
                        && m.sender_id > 0
                        && !matches!(
                            m.content,
                            MessageContent::Service { .. } | MessageContent::LocalBotAssistCard(_)
                        )
                })
                .map(|m| m.sender_id)
                .collect::<HashSet<_>>()
                .len()
                > 1
    }

    pub fn pinned_popover_entries(&self) -> Vec<(u64, String, String)> {
        let mut out: Vec<(u64, String, String)> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(cid) = self.active_chat_id {
            if let Some(entries) = self.chat_pinned_entries.get(&cid) {
                for e in entries.iter().rev() {
                    if seen.insert(e.msg_id) {
                        out.push((e.msg_id, e.sender_name.clone(), e.preview_text.clone()));
                    }
                }
            }
        }
        for m in self.messages.iter().rev().filter(|m| m.is_pinned) {
            if seen.insert(m.id) {
                let snippet = match &m.content {
                    MessageContent::Text { text, .. } => {
                        text.lines().next().unwrap_or(text).to_string()
                    }
                    MessageContent::Media { caption, .. }
                    | MessageContent::Album { caption, .. }
                    | MessageContent::Animation { caption, .. } => {
                        caption.clone().unwrap_or_else(|| "Media".to_string())
                    }
                    MessageContent::Document {
                        file_name, caption, ..
                    } => caption.clone().unwrap_or_else(|| format!("📄 {file_name}")),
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
                    MessageContent::Poll { question, .. } => question.clone(),
                    MessageContent::Todo(todo) => format!("☑️ {}", todo.title),
                    MessageContent::WebPage { title, url, .. } => {
                        title.clone().unwrap_or_else(|| url.clone())
                    }
                    MessageContent::Venue { title, .. } => format!("📍 {title}"),
                    MessageContent::Dice { emoji, value } => format!("{emoji} ({value})"),
                    _ => "Message".to_string(),
                };
                out.push((m.id, m.sender_name.clone(), snippet));
            }
        }
        out
    }

    pub fn reset(&mut self) {
        self.clear_selection();
        self.dismiss_toast_banner();
        self.active_fabushi_bot = None;
        self.chat_histories.clear();
        self.local_message_anchors.clear();
        self.pending_local_bot_nonces.clear();
        self.hydrated_stale_browser_card_ids.clear();
        self.chat_pinned_messages.clear();
        self.chat_pinned_entries.clear();
        self.message_expirations.clear();
        self.chat_scroll_positions.clear();
        self.message_meta.clear();
        self.revealed_spoilers.clear();
        self.expanded_quotes.clear();
        self.bot_description_card = None;
        self.show_bot_start_bar = false;
        self.is_bot_chat = false;
        self.bot_activity_state = "idle".to_string();
        self.bot_activity_detail = None;
        self.bot_activity_started_at_ms = None;
        self.bot_activity_tick_gen = self.bot_activity_tick_gen.wrapping_add(1);
        self.bot_activity_steps_expanded = false;
        self.live_agent_steps.clear();
        self.message_agent_steps.clear();
        self.message_turn_traces.clear();
        self.message_turn_durations_ms.clear();
        self.close_turn_trace_modal();
        self.expanded_error_msg_ids.clear();
        self.expanded_steps_msg_ids.clear();
        self.expanded_long_msg_ids.clear();
        self.is_viewer_owner_fabushi_bot = false;
        self.pending_bot_start = false;
        self.room_agent_states.clear();
        self.pending_stage_action = None;
        self.permission_dock.sync_requests(Vec::new());
        self.peer_user_id = None;
        self.group_member_tiles.clear();
        self.group_member_briefs.clear();
        self.group_header_members.clear();
        self.bot_hues_by_user_id.clear();
        self.bot_avatar_specs_by_user_id.clear();
        self.clear_all_bot_card_drafts();
        self.is_loading_history = false;
        self.is_loading_workspace = false;
        self.loaded_history_chats.clear();
        self.pinned_popover_open = false;
        self.context_usage = None;
        self.context_usage_by_chat.clear();
        self.context_popover_open = false;
        self.context_breakdown_expanded = false;
        self.compaction_tick_gen = self.compaction_tick_gen.wrapping_add(1);
        self.clear_model_picker_state();
        self.active_thread_id = None;
        self.thread_tabs.clear();
        self.thread_tab_seq = 0;
        self.thread_tab_menu_id = None;
        self.close_side_chats_popover();
        self.side_chats_suppress_hover_until = None;
        self.side_chats_collapsed = false;
        self.side_chats_search_query.clear();
        self.side_chats_trigger_bounds_probe.set(None);
        self.profile_popover_open = false;
        self.profile_avatar_transition_hidden = false;
        self.compact_floating_overlay = false;
        self.chat_thread_tabs.clear();
        self.chat_active_thread_ids.clear();
        self.thread_messages.clear();
        self.side_chat_server_msg_owners.clear();
        self.scroll_rail_hovered = false;
        self.scroll_rail_hovered_turn_idx = None;
        self.chat_custom_colors.clear();
        self.chat_bg_tint_hex = None;
        self.explicit_bubble_accent_hex = None;
        self.active_side_panel_width_px = 0.0;
        self.is_bot_companion_open = false;
        self.is_channel_isolated = false;
        self.is_archived_chat = false;
        self.no_forwards = false;
        self.chat_no_forwards.clear();
        self.pending_bot_action = None;
        self.pending_bot_action_msg_id = None;
        self.direct_dm = DirectDmState::default();
        self.direct_dm_draft.clear();
        self.channel_activity =
            crate::components::bloub_avatar::ChannelActivityIndicatorState::default();
    }

    /// Applies (or resets) the active chat's custom color across both the OKLab backdrop tint
    /// and WCAG-safe outgoing bubble palette, persisting per-chat across `set_chat` (`PAIR-02`).
    pub fn apply_chat_color(&mut self, color_hex: Option<String>) {
        let normalized = color_hex
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        self.chat_bg_tint_hex = normalized.clone();
        self.explicit_bubble_accent_hex = normalized.clone();
        if let Some(cid) = self.active_chat_id {
            if let Some(hex) = normalized {
                self.chat_custom_colors.insert(cid, hex);
            } else {
                self.chat_custom_colors.remove(&cid);
            }
        }
    }

    /// Returns the live OKLab-clamped OpenBot stage backdrop hex for the active chat (`PAIR-02`).
    pub fn resolved_backdrop_hex(&self) -> String {
        resolve_openbot_stage_backdrop_hex(&self.palette, self.chat_bg_tint_hex.as_deref())
    }

    /// Resolves the live message-row palette for the active chat, applying any explicit
    /// per-chat color override with WCAG contrast-safe outgoing text color (`PAIR-02`).
    pub fn resolved_message_row_palette(&self) -> TdesktopThemePalette {
        let mut row_palette = self.palette;
        if row_palette.is_apple_style() {
            if let Some(ref accent_hex) = self.explicit_bubble_accent_hex {
                if let Some(rgb_u32) =
                    crate::components::avatar::parse_fabushi_hex_color(accent_hex)
                {
                    row_palette.msg_out_bg = rgb_u32;
                    row_palette.msg_out_bg_top = rgb_u32;
                    row_palette.msg_out_bg_bottom = rgb_u32;
                    let dark_fg = solid_bubble_takes_dark_text(accent_hex);
                    row_palette.msg_out_fg = solid_bubble_text_rgb(accent_hex);
                    row_palette.msg_out_secondary_fg = if dark_fg { 0x4A4A4F } else { 0xDCDCDC };
                }
            }
        }
        row_palette
    }

    /// Computes the workspace-relative layout of the floating in-chat search pill (`PAIR-14`).
    pub fn chat_search_bar_layout(&self) -> ChatSearchBarLayout {
        compute_chat_search_bar_layout(
            self.search_open,
            &self.search_query,
            self.search_match_cursor,
            self.search_match_ids.len(),
            self.active_side_panel_width_px,
        )
    }

    pub fn sync_measured_row_heights(&mut self) -> bool {
        let mut changed = false;
        let probe = self.row_heights_probe.borrow();
        for (&msg_id, &measured_h) in probe.iter() {
            if self.row_height_cache.update_measured_height(msg_id, measured_h) {
                changed = true;
            }
        }
        changed
    }

    pub fn configure_for_cloud_workspace(&mut self, _server_url: &str, _username: Option<&str>) {
        self.reset();
    }

    pub fn set_active_fabushi_bot(
        &mut self,
        bot: Option<fabushi_proto::miniapp_contracts::FabushiBotSummaryDto>,
    ) {
        if let Some(ref b) = bot {
            self.is_bot_chat = true;
            if !self.is_group_chat {
                let dn = b.display_name.trim();
                let preserve_default_welcome = self
                    .active_chat_id
                    .is_some_and(|cid| (700_000_000..750_000_000).contains(&cid))
                    && self.chat_title == "Telegram Official Bot"
                    && dn == "Fabushi AI";
                if !dn.is_empty() && !preserve_default_welcome {
                    self.chat_title = dn.to_string();
                    let init = crate::views::app_shell::shell_truth::derive_initials(dn);
                    if !init.is_empty() {
                        self.chat_avatar_initials = init;
                    }
                }
            }
            let pm = b.preferred_model.trim();
            if !pm.is_empty()
                && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(pm)
            {
                self.active_model_label = pm.to_string();
                self.model_picker.ensure_selected_provider(Some(pm));
            }
            let tl = b.thinking_level.trim();
            if !tl.is_empty() {
                self.active_thinking_effort = tl.to_string();
            }
        }
        self.active_fabushi_bot = bot;
    }

    pub fn set_bot_activity(&mut self, state: &str, detail: Option<String>) {
        let trimmed = state.trim();
        let next_state = if trimmed.is_empty() {
            "idle".to_string()
        } else {
            trimmed.to_string()
        };
        let now_ms = stage_now_ms();
        let was_idle = self.bot_activity_state.eq_ignore_ascii_case("idle");
        let is_now_idle = next_state.eq_ignore_ascii_case("idle");
        if is_now_idle {
            self.bot_activity_started_at_ms = None;
            self.bot_activity_steps_expanded = false;
            self.bot_activity_tick_gen = self.bot_activity_tick_gen.wrapping_add(1);
            self.finish_streaming_reveal();
            self.apply_session_run_event(
                RunEvent::TurnFinished {
                    interrupted: false,
                    now_ms,
                },
                now_ms,
            );
        } else {
            if was_idle || self.bot_activity_started_at_ms.is_none() {
                self.bot_activity_started_at_ms = Some(now_ms);
            }
            let lower = next_state.to_ascii_lowercase();
            let signals = RunSignals {
                preparing: lower.contains("prepar"),
                waiting_user: lower.contains("wait_user") || lower.contains("approval"),
                thinking: lower.contains("think") || lower.contains("reason"),
                active_shells: usize::from(lower.contains("shell") || lower.contains("bash")),
                active_scripts: usize::from(lower.contains("script")),
                active_subagents: usize::from(lower.contains("subagent")),
                ..RunSignals::default()
            };
            let ev = if self.session_run_state.is_active() {
                RunEvent::ActivityUpdated { signals }
            } else {
                RunEvent::TurnStarted { signals }
            };
            self.apply_session_run_event(ev, now_ms);
        }
        self.bot_activity_state = next_state;
        self.bot_activity_detail = detail.filter(|d| !d.trim().is_empty());
    }

    pub fn set_streaming_bot_draft(&mut self, chat_id: u64, bot_user_id: u64, text: String) {
        if text.trim().is_empty() {
            self.clear_streaming_bot_draft(chat_id, Some(bot_user_id));
            return;
        }
        self.streaming_bot_drafts_by_chat
            .insert(chat_id, (bot_user_id, text.clone()));
        if self.active_chat_id == Some(chat_id) {
            self.streaming_bot_draft = Some((bot_user_id, text));
        }
    }

    pub fn clear_streaming_bot_draft(&mut self, chat_id: u64, bot_user_id: Option<u64>) {
        let should_clear = match (self.streaming_bot_drafts_by_chat.get(&chat_id), bot_user_id) {
            (Some((existing_uid, _)), Some(uid)) => *existing_uid == uid || uid == 0,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_clear {
            self.streaming_bot_drafts_by_chat.remove(&chat_id);
        }
        if self.active_chat_id == Some(chat_id) {
            let active_clear = match (&self.streaming_bot_draft, bot_user_id) {
                (Some((existing_uid, _)), Some(uid)) => *existing_uid == uid || uid == 0,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if active_clear {
                self.streaming_bot_draft = None;
            }
        }
    }

    pub fn set_bot_prestart_state(
        &mut self,
        description_card: Option<String>,
        show_start_bar: bool,
        is_viewer_owner_fabushi: bool,
    ) {
        self.bot_description_card = description_card;
        self.show_bot_start_bar = show_start_bar;
        self.is_viewer_owner_fabushi_bot = is_viewer_owner_fabushi;
        if !show_start_bar {
            self.pending_bot_start = false;
        }
    }

    pub fn set_chat(
        &mut self,
        chat_id: u64,
        title: &str,
        subtitle: &str,
        initials: &str,
        color: u32,
    ) {
        if let Some(prev_id) = self.active_chat_id {
            if !self.draft_side_chat {
                if let Some(prev_tid) = self.active_thread_id.clone() {
                    self.thread_messages
                        .insert((prev_id, prev_tid.clone()), self.messages.clone());
                    self.chat_active_thread_ids.insert(prev_id, prev_tid);
                } else {
                    self.chat_histories.insert(prev_id, self.messages.clone());
                    self.chat_active_thread_ids.remove(&prev_id);
                }
            }
            if self.thread_tabs.is_empty() {
                self.chat_thread_tabs.remove(&prev_id);
            } else {
                self.chat_thread_tabs
                    .insert(prev_id, self.thread_tabs.clone());
            }
            self.chat_pinned_messages
                .insert(prev_id, self.pinned_message.clone());
            self.chat_scroll_positions
                .insert(prev_id, (self.scroll_handle.offset(), self.is_at_bottom()));
        }
        if self.active_chat_id != Some(chat_id) {
            self.dismiss_toast_banner();
            self.copied_code_msg = None;
            self.active_fabushi_bot = None;
            self.room_agent_states.clear();
            self.active_context_menu = None;
            self.context_menu_reactions_expanded = false;
            self.pending_reply = None;
            self.is_muted_chat = false;
            self.is_pinned_chat = false;
            self.is_peer_blocked = false;
            self.is_group_chat = false;
            self.is_saved_messages = false;
            self.message_ttl_seconds = 0;
            self.bot_description_card = None;
            self.show_bot_start_bar = false;
            self.is_bot_chat = false;
            self.bot_activity_state = "idle".to_string();
            self.bot_activity_detail = None;
            self.bot_activity_started_at_ms = None;
            self.bot_activity_steps_expanded = false;
            self.flush_streaming_reveal();
            self.streaming_bot_draft = self.streaming_bot_drafts_by_chat.get(&chat_id).cloned();
            self.live_agent_steps.clear();
            self.is_viewer_owner_fabushi_bot = false;
            self.pending_bot_start = false;
            self.active_bot_card_field = None;
            self.bot_assist_ime_preedit = None;
            self.pending_bot_assist_action = None;
            self.peer_user_id = None;
            self.group_member_tiles.clear();
            self.group_member_briefs.clear();
            self.group_header_members.clear();
            self.permission_dock.sync_requests(Vec::new());
            self.draft_side_chat = false;
            self.thread_tabs = self
                .chat_thread_tabs
                .get(&chat_id)
                .cloned()
                .unwrap_or_default();
            self.active_thread_id = self
                .chat_active_thread_ids
                .get(&chat_id)
                .filter(|tid| self.thread_tabs.iter().any(|(id, _)| id == *tid))
                .cloned();
            if self.active_thread_id.is_none() {
                self.chat_active_thread_ids.remove(&chat_id);
            }
            self.thread_tab_seq = self
                .thread_tabs
                .iter()
                .filter_map(|(tid, _)| tid.strip_prefix("thread-")?.parse::<u64>().ok())
                .max()
                .unwrap_or(0);
            self.thread_tab_menu_id = None;
            self.close_side_chats_popover();
            self.side_chats_suppress_hover_until = None;
            self.side_chats_search_query.clear();
            self.side_chats_trigger_bounds_probe.set(None);
            self.profile_popover_open = false;
            self.expanded_error_msg_ids.clear();
            self.expanded_steps_msg_ids.clear();
            self.expanded_long_msg_ids.clear();
            let saved_color = self.chat_custom_colors.get(&chat_id).cloned();
            self.chat_bg_tint_hex = saved_color.clone();
            self.explicit_bubble_accent_hex = saved_color;
            self.bot_override_model = None;
            self.active_thinking_effort.clear();
            self.can_override_bot_model = false;
            self.can_edit_thinking_effort = false;
            self.active_model_label = if self.model_needs_provider_selection {
                String::new()
            } else {
                self.settings_default_model.clone()
            };
            self.channel_activity =
                crate::components::bloub_avatar::ChannelActivityIndicatorState::default();
        }
        self.active_chat_id = Some(chat_id);
        self.chat_title = title.to_string();
        self.chat_subtitle = subtitle.to_string();
        self.chat_avatar_initials = initials.to_string();
        self.chat_avatar_color = color;
        self.active_context_menu = None;
        self.context_menu_reactions_expanded = false;
        self.hovered_message_id = None;
        self.hovered_gutter_id = None;
        self.hovered_action_row_id = None;
        self.hovered_reaction_bar_id = None;
        self.hovered_reaction_bridge_id = None;
        self.quick_strip_msg_id = None;
        self.hover_grace = None;
        self.hover_grace_generation = self.hover_grace_generation.wrapping_add(1);
        self.reaction_picker_msg_id = None;
        self.clear_text_selection();
        self.measured_text_runs.borrow_mut().clear();
        self.bubble_widths_probe.borrow_mut().clear();
        self.bubble_bounds_probe.borrow_mut().clear();
        self.row_heights_probe.borrow_mut().clear();
        self.row_height_cache.measured_heights.clear();
        self.selected_message_ids.clear();
        self.select_mode_active = false;
        self.more_menu_open = false;
        self.ttl_submenu_open = false;
        self.pinned_popover_open = false;
        self.model_picker_open = false;
        self.context_popover_open = false;
        self.context_breakdown_expanded = false;
        self.context_usage = self.context_usage_by_chat.get(&chat_id).cloned();
        self.close_side_chats_popover();
        self.profile_popover_open = false;
        self.profile_avatar_transition_hidden = false;
        self.scroll_rail_hovered = false;
        self.scroll_rail_hovered_turn_idx = None;
        self.search_open = false;
        self.search_query.clear();
        self.search_match_ids.clear();
        self.search_match_cursor = 0;
        self.search_filter_sender_id = None;
        self.search_filter_date_preset = InChatDateFilter::Any;
        self.search_filter_media_type = None;
        self.pending_in_chat_search = None;
        self.search_remote_hits.clear();
        self.active_comments_thread = None;
        self.no_forwards = self
            .chat_no_forwards
            .get(&chat_id)
            .copied()
            .unwrap_or(false);
        self.scheduled_queue_open = false;
        self.scheduled_messages.clear();
        self.active_saved_tag_filter = None;

        // 1. Cleanly load history for the active thread (Side Chat vs Main Chat) without cross-chat or cross-thread bleeding
        self.messages = if self.draft_side_chat {
            Vec::new()
        } else if let Some(ref tid) = self.active_thread_id {
            self.thread_messages
                .get(&(chat_id, tid.clone()))
                .cloned()
                .unwrap_or_default()
        } else {
            self.chat_histories
                .get(&chat_id)
                .cloned()
                .unwrap_or_default()
        };
        if self.draft_side_chat
            || self.active_thread_id.is_some()
            || !self.messages.is_empty()
            || self.loaded_history_chats.contains(&chat_id)
        {
            self.is_loading_history = false;
        }
        self.row_height_cache.mark_dirty();

        // 2. Cleanly load pinned banner without cross-chat bleeding + sync multi-pin tracker
        let mut pinned_ids: Vec<i64> = self
            .messages
            .iter()
            .filter(|m| m.is_pinned)
            .map(|m| m.id as i64)
            .collect();
        if let Some(entries) = self.chat_pinned_entries.get(&chat_id) {
            for e in entries {
                let id = e.msg_id as i64;
                if !pinned_ids.contains(&id) {
                    pinned_ids.push(id);
                }
            }
        }
        self.pinned_tracker.set_pinned_ids(pinned_ids);
        self.pinned_tracker.reset_to_latest();
        self.pinned_message = self
            .chat_pinned_entries
            .get(&chat_id)
            .and_then(|v| {
                let active_id = self.pinned_tracker.current_msg_id().map(|id| id as u64);
                active_id
                    .and_then(|aid| v.iter().find(|e| e.msg_id == aid))
                    .or_else(|| v.last())
                    .map(|e| e.preview_text.clone())
            })
            .or_else(|| self.chat_pinned_messages.get(&chat_id).cloned().flatten())
            .or_else(|| {
                self.messages
                    .iter()
                    .rev()
                    .find(|m| m.is_pinned)
                    .and_then(|m| match &m.content {
                        MessageContent::Text { text, .. } => {
                            Some(text.lines().next().unwrap_or(text).to_string())
                        }
                        MessageContent::Media { caption, .. }
                        | MessageContent::Album { caption, .. } => caption.clone(),
                        _ => None,
                    })
            });

        // 3. Restore scroll position or scroll to bottom
        if let Some(&(saved_offset, was_at_bottom)) = self.chat_scroll_positions.get(&chat_id) {
            if !was_at_bottom {
                self.scroll_handle.set_offset(saved_offset);
                self.is_anchored_to_bottom = false;
            } else {
                self.scroll_to_bottom();
            }
        } else {
            self.scroll_to_bottom();
        }
    }
    /// Returns `true` when the message row (bubble, gutter, action bar stack, reaction overlay,
    /// picker, or hover-grace window) should display its hover quick actions.
    pub fn is_message_row_hovered(&self, msg_id: u64) -> bool {
        if !self.selected_message_ids.is_empty()
            || self.select_mode_active
            || self.profile_popover_open
        {
            return false;
        }
        self.hovered_message_id == Some(msg_id)
            || self.hovered_gutter_id == Some(msg_id)
            || self.hovered_action_row_id == Some(msg_id)
            || self.hovered_reaction_bar_id == Some(msg_id)
            || self.hovered_reaction_bridge_id == Some(msg_id)
            || self.reaction_picker_msg_id == Some(msg_id)
            || self
                .active_context_menu
                .as_ref()
                .is_some_and(|m| m.message_id == msg_id)
            || self.hover_grace.is_some_and(|(gid, _)| gid == msg_id)
    }

    /// Returns `true` if there is a non-empty partial text selection active in any message.
    pub fn has_text_selection(&self) -> bool {
        self.text_selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    /// Returns the currently selected partial text across any message, if non-empty.
    pub fn selected_text_for_copy(&self) -> Option<String> {
        self.text_selection.as_ref().and_then(|s| s.selected_text())
    }

    /// Returns the currently selected partial text if it belongs to `msg_id`.
    pub fn selected_text_for_message(&self, msg_id: u64) -> Option<String> {
        self.text_selection
            .as_ref()
            .filter(|s| s.msg_id == msg_id)
            .and_then(|s| s.selected_text())
    }

    /// Clears any active partial message text selection and returns `true` if anything changed.
    pub fn clear_text_selection(&mut self) -> bool {
        let had =
            self.text_selection.take().is_some() || self.pending_rich_text_click.take().is_some();
        self.text_selection_dragging_flag.set(false);
        had
    }

    /// Copies the currently selected partial message text to clipboard and shows a toast banner.
    pub fn copy_selected_message_text_to_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        if self.no_forwards {
            let toast = crate::i18n::tr_str(
                &self.lang_id,
                "此会话禁止转发和复制内容",
                "Forwarding and copying are restricted in this chat",
            )
            .to_string();
            self.show_toast_banner(toast, cx);
            return false;
        }
        if let Some(selected) = self.selected_text_for_copy() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
            let toast = crate::i18n::tr_key_or(
                &self.lang_id,
                "lng_copied_to_clipboard",
                "Copied to clipboard",
            )
            .to_string();
            self.show_toast_banner(toast, cx);
            return true;
        }
        false
    }

    fn snapshot_measured_runs(
        &self,
        msg_id: u64,
    ) -> Vec<crate::views::stage::selectable_text::SelectableTextRunSnapshot> {
        let guard = self.measured_text_runs.borrow();
        let Some(runs) = guard.get(&msg_id) else {
            return Vec::new();
        };
        let mut snaps: Vec<_> = runs.iter().map(MeasuredTextRun::snapshot).collect();
        snaps.sort_by_key(|s| s.run_index);
        snaps
    }

    /// Hit-tests `position` (window coordinates) against a message's measured text runs to find
    /// the exact hyperlink URL under the cursor for right-click link actions.
    pub fn link_url_at_position(&self, msg_id: u64, position: Point<Pixels>) -> Option<String> {
        let guard = self.measured_text_runs.borrow();
        let runs = guard.get(&msg_id)?;
        crate::views::stage::selectable_text::hit_test_link_url_in_runs(runs, position)
    }

    pub(crate) fn build_text_selection_context(
        &self,
        msg_id: u64,
        is_outgoing: bool,
        palette: &TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> RichTextSelectionContext {
        let selection_bg = if palette.is_apple_style() && is_outgoing {
            Hsla::from(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.34))
        } else if palette.mode.is_dark() {
            Hsla::from(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.42))
        } else {
            Hsla::from(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.26))
        };
        let weak = cx.weak_entity();
        let on_mouse_down: Rc<dyn Fn(SelectableTextMouseDown, &mut Window, &mut App)> =
            Rc::new(move |ev, _window, app| {
                let _ = weak.update(app, |this, view_cx| {
                    this.handle_selectable_text_mouse_down(ev, view_cx);
                });
            });
        RichTextSelectionContext::new(
            msg_id,
            self.text_selection.clone(),
            self.measured_text_runs.clone(),
            selection_bg,
            on_mouse_down,
        )
        .with_no_forwards(self.no_forwards)
    }

    pub(crate) fn handle_selectable_text_mouse_down(
        &mut self,
        ev: SelectableTextMouseDown,
        cx: &mut Context<Self>,
    ) {
        if self.select_mode_active || !self.selected_message_ids.is_empty() {
            return;
        }
        self.reaction_picker_msg_id = None;
        self.active_context_menu = None;
        self.context_menu_reactions_expanded = false;

        let snaps = self.snapshot_measured_runs(ev.msg_id);
        let run_text = snaps
            .iter()
            .find(|r| r.run_index == ev.run_index)
            .map(|r| r.text.as_str())
            .unwrap_or("");

        if ev.click_count >= 3 {
            self.pending_rich_text_click = None;
            self.text_selection_dragging_flag.set(false);
            self.text_selection = Some(MessageTextSelection {
                msg_id: ev.msg_id,
                anchor: MessageTextCursor {
                    run_index: ev.run_index,
                    byte_offset: 0,
                },
                head: MessageTextCursor {
                    run_index: ev.run_index,
                    byte_offset: run_text.len(),
                },
                is_dragging: false,
                runs: snaps,
            });
            cx.notify();
            return;
        }

        if ev.click_count == 2 {
            self.pending_rich_text_click = None;
            self.text_selection_dragging_flag.set(false);
            let range = word_range_at(run_text, ev.byte_offset);
            self.text_selection = Some(MessageTextSelection {
                msg_id: ev.msg_id,
                anchor: MessageTextCursor {
                    run_index: ev.run_index,
                    byte_offset: range.start,
                },
                head: MessageTextCursor {
                    run_index: ev.run_index,
                    byte_offset: range.end,
                },
                is_dragging: false,
                runs: snaps,
            });
            cx.notify();
            return;
        }

        let cursor = MessageTextCursor {
            run_index: ev.run_index,
            byte_offset: ev.byte_offset,
        };
        let anchor = if ev.shift_held {
            self.text_selection
                .as_ref()
                .filter(|s| s.msg_id == ev.msg_id)
                .map(|s| s.anchor)
                .unwrap_or(cursor)
        } else {
            cursor
        };
        self.pending_rich_text_click = ev.pending_click.map(|action| PendingRichTextClick {
            msg_id: ev.msg_id,
            position: ev.position,
            action,
        });
        self.text_selection = Some(MessageTextSelection {
            msg_id: ev.msg_id,
            anchor,
            head: cursor,
            is_dragging: true,
            runs: snaps,
        });
        self.text_selection_dragging_flag.set(true);
        cx.notify();
    }

    pub(crate) fn start_bubble_text_selection_at(
        &mut self,
        msg_id: u64,
        position: Point<Pixels>,
        shift_held: bool,
        cx: &mut Context<Self>,
    ) {
        if self.select_mode_active || !self.selected_message_ids.is_empty() {
            return;
        }
        self.reaction_picker_msg_id = None;
        self.active_context_menu = None;
        self.context_menu_reactions_expanded = false;
        self.pending_rich_text_click = None;

        let hit = {
            let guard = self.measured_text_runs.borrow();
            guard
                .get(&msg_id)
                .and_then(|runs| hit_test_message_runs(runs, position))
        };
        let Some(cursor) = hit else {
            if self.clear_text_selection() {
                cx.notify();
            }
            return;
        };
        let snaps = self.snapshot_measured_runs(msg_id);
        let anchor = if shift_held {
            self.text_selection
                .as_ref()
                .filter(|s| s.msg_id == msg_id)
                .map(|s| s.anchor)
                .unwrap_or(cursor)
        } else {
            cursor
        };
        self.text_selection = Some(MessageTextSelection {
            msg_id,
            anchor,
            head: cursor,
            is_dragging: true,
            runs: snaps,
        });
        self.text_selection_dragging_flag.set(true);
        cx.notify();
    }

    pub(crate) fn handle_text_selection_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(msg_id) = self
            .text_selection
            .as_ref()
            .filter(|s| s.is_dragging)
            .map(|s| s.msg_id)
        else {
            self.text_selection_dragging_flag.set(false);
            return;
        };

        if event.pressed_button != Some(MouseButton::Left) {
            self.text_selection_dragging_flag.set(false);
            if let Some(sel) = self.text_selection.as_mut() {
                sel.is_dragging = false;
                if sel.is_empty() {
                    self.text_selection = None;
                }
            }
            self.pending_rich_text_click = None;
            cx.notify();
            return;
        }

        let new_head = {
            let guard = self.measured_text_runs.borrow();
            guard
                .get(&msg_id)
                .and_then(|runs| hit_test_message_runs(runs, event.position))
        };
        let Some(new_head) = new_head else {
            return;
        };
        let snaps = self.snapshot_measured_runs(msg_id);
        if let Some(sel) = self.text_selection.as_mut() {
            let changed = sel.head != new_head;
            sel.head = new_head;
            if !snaps.is_empty() {
                sel.runs = snaps;
            }
            if !sel.is_empty() {
                self.pending_rich_text_click = None;
            }
            if changed {
                cx.notify();
            }
        }
    }

    pub(crate) fn finish_text_selection_mouse_up(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<Rc<dyn Fn(&mut Window, &mut App)>> {
        self.text_selection_dragging_flag.set(false);
        let pending_click = self.pending_rich_text_click.take();

        let is_empty = if let Some(sel) = self.text_selection.as_mut() {
            sel.is_dragging = false;
            sel.is_empty()
        } else {
            true
        };

        if is_empty {
            self.text_selection = None;
            cx.notify();
            if let Some(click) = pending_click {
                let dx = f32::from(position.x) - f32::from(click.position.x);
                let dy = f32::from(position.y) - f32::from(click.position.y);
                if (dx * dx + dy * dy).sqrt() <= 6.0 {
                    return Some(click.action);
                }
            }
            return None;
        }

        cx.notify();
        None
    }

    fn build_visible_message_rows_apple(
        &self,
        start_idx: usize,
        end_idx: usize,
        is_group_chat: bool,
        stage_w: f32,
        highlight_paint: Option<(u64, ChatPaintHighlight)>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let total_msgs = self.messages.len();
        let selected_set: HashSet<u64> = self.selected_message_ids.iter().copied().collect();
        let has_any_selection = self.select_mode_active || !selected_set.is_empty();
        let mut message_rows = Vec::with_capacity(if total_msgs == 0 {
            0
        } else {
            end_idx - start_idx + 1
        });
        if total_msgs == 0 {
            return message_rows;
        }
        let last_outgoing_id = self
            .messages
            .iter()
            .rev()
            .find(|m| {
                m.direction == MessageDirection::Outgoing
                    && !matches!(m.content, MessageContent::Service { .. })
            })
            .map(|m| m.id);

        let row_palette = self.resolved_message_row_palette();
        let is_direct_human =
            !is_group_chat && !self.is_bot_chat && self.active_fabushi_bot.is_none();

        let tag_filter_ids = self.active_saved_tag_message_ids();
        for idx in start_idx..=end_idx.min(total_msgs.saturating_sub(1)) {
            let raw_msg = &self.messages[idx];
            if let Some(ref allowed) = tag_filter_ids {
                if !allowed.contains(&raw_msg.id) {
                    continue;
                }
            }
            let msg_cow: std::borrow::Cow<'_, MessageItemModel> = match &raw_msg.content {
                MessageContent::Text { text, is_edited } => {
                    if let Some(vis) = self.streaming_reveal_display_text(raw_msg.id, text) {
                        let mut cloned = raw_msg.clone();
                        cloned.content = MessageContent::Text {
                            text: vis.to_string(),
                            is_edited: *is_edited,
                        };
                        std::borrow::Cow::Owned(cloned)
                    } else {
                        std::borrow::Cow::Borrowed(raw_msg)
                    }
                }
                _ => std::borrow::Cow::Borrowed(raw_msg),
            };
            let msg = msg_cow.as_ref();
            let (attached_prev, attached_next) = compute_attachment(&self.messages, idx);
            let is_outgoing = msg.direction == MessageDirection::Outgoing;
            let group = BubbleGroupLayout {
                attached_to_prev: attached_prev,
                attached_to_next: attached_next,
                show_sender_name: !is_outgoing && !attached_prev && is_group_chat,
                show_bottom_avatar: !is_outgoing && !attached_next,
                show_tail: false,
                reserve_avatar_column: !is_outgoing && is_group_chat,
            };
            let meta = self.message_meta.get(&msg.id);
            let prev_date = if idx > 0 {
                self.message_meta
                    .get(&self.messages[idx - 1].id)
                    .and_then(|m| m.date_group_label.as_deref())
            } else {
                None
            };
            let cur_date = meta.and_then(|m| m.date_group_label.as_deref());
            let date_divider = match (prev_date, cur_date) {
                (Some(p), Some(c)) if p != c => Some(c),
                (None, Some(c)) if idx == 0 => Some(c),
                _ => None,
            };
            let hl_alpha = highlight_paint
                .as_ref()
                .and_then(|(hid, p)| {
                    if *hid == msg.id {
                        Some(p.opacity)
                    } else {
                        None
                    }
                })
                .unwrap_or(0.0);

            let (is_within_viewport, reaction_overlay_layout) =
                self.compute_reaction_overlay_layout(idx, msg, group.reserve_avatar_column);
            let overlay_mode = if is_within_viewport {
                self.reaction_overlay_mode(msg.id)
            } else {
                None
            };
            let is_last_outgoing = last_outgoing_id == Some(msg.id);
            let is_row_hovered = self.is_message_row_hovered(msg.id);
            let text_selection_ctx = (!has_any_selection)
                .then(|| self.build_text_selection_context(msg.id, is_outgoing, &row_palette, cx));
            let sender_hue_name = self
                .bot_hues_by_user_id
                .get(&msg.sender_id)
                .map(String::as_str);
            let sender_avatar_spec = self
                .bot_avatar_specs_by_user_id
                .get(&msg.sender_id)
                .map(|(seed, shape, color)| (seed.as_str(), shape.as_str(), color.as_str()));
            let sender_is_bot = self.bot_hues_by_user_id.contains_key(&msg.sender_id)
                || sender_avatar_spec.is_some();
            let turn_steps = self
                .message_agent_steps
                .get(&msg.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let bubble_row = render_message_row_openbot(
                msg,
                meta,
                self.active_fabushi_bot.as_ref(),
                group,
                stage_w,
                selected_set.contains(&msg.id),
                has_any_selection,
                is_last_outgoing,
                is_row_hovered,
                overlay_mode,
                reaction_overlay_layout,
                Some(self.bubble_widths_probe.clone()),
                Some(self.bubble_bounds_probe.clone()),
                Some(self.row_heights_probe.clone()),
                hl_alpha,
                self.unread_anchor_msg_id == Some(msg.id),
                date_divider,
                &self.revealed_spoilers,
                &self.expanded_quotes,
                self.copied_code_msg,
                Some(BotAssistRenderContext {
                    login_drafts: &self.bot_assist_login_drafts,
                    click_drafts: &self.bot_assist_click_drafts,
                    domain_prompts: &self.bot_assist_domain_prompts,
                    active_field: self.active_bot_card_field.as_ref(),
                    ime_preedit: self.bot_assist_ime_preedit.as_deref(),
                    agent_name: self
                        .active_fabushi_bot
                        .as_ref()
                        .map(|b| b.display_name.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            (!self.chat_title.trim().is_empty()).then_some(self.chat_title.as_str())
                        }),
                }),
                OpenBotBubbleExtra {
                    is_group_chat,
                    is_direct_human,
                    sender_hue_name,
                    sender_is_bot,
                    sender_avatar_spec,
                    error_expanded: self.expanded_error_msg_ids.contains(&msg.id),
                    steps_expanded: self.expanded_steps_msg_ids.contains(&msg.id),
                    long_expanded: self.expanded_long_msg_ids.contains(&msg.id),
                    turn_steps,
                    turn_duration_ms: self.message_turn_durations_ms.get(&msg.id).copied(),
                    has_turn_trace: self.message_turn_traces.contains_key(&msg.id),
                    text_selection: text_selection_ctx.as_ref(),
                    pending_callback_buttons: Some(&self.pending_callback_buttons),
                },
                &row_palette,
                &self.lang_id,
                window,
                cx,
                |this, action, cx| this.handle_bubble_action(action, cx),
            );
            message_rows.push(bubble_row);
        }
        message_rows
    }

    /// Interactive right-edge OpenBot `ChatScrollRail` minimap (`>= 3` messages).
    fn render_scroll_rail_minimap(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.messages.len() < 3 {
            return None;
        }
        // Collect lightweight `(msg_idx, msg_id)` anchors with zero String allocations.
        let mut turns: Vec<(usize, u64)> = Vec::new();
        for (i, msg) in self.messages.iter().enumerate() {
            if matches!(msg.content, MessageContent::Service { .. }) {
                continue;
            }
            if msg.direction == MessageDirection::Outgoing || turns.is_empty() {
                turns.push((i, msg.id));
            }
        }
        let sr_layout = compute_scroll_rail_layout(self.messages.len(), turns.len());
        if !sr_layout.visible {
            return None;
        }
        let max_ticks = 40usize;
        let sampled: Vec<(usize, u64)> = if turns.len() <= max_ticks {
            turns
        } else {
            let step = turns.len() as f32 / max_ticks as f32;
            (0..max_ticks)
                .map(|i| {
                    let idx = ((i as f32 * step).floor() as usize).min(turns.len() - 1);
                    turns[idx]
                })
                .collect()
        };

        let ob = self.palette.openbot_palette();
        let is_dark = self.palette.mode.is_dark();
        let rail_hovered = self.scroll_rail_hovered;
        let hovered_idx = self.scroll_rail_hovered_turn_idx;
        let tooltip_entry = if rail_hovered {
            hovered_idx
                .and_then(|ix| sampled.get(ix).copied())
                .and_then(|(msg_idx, msg_id)| {
                    let msg = self.messages.get(msg_idx)?;
                    let title_snip = match &msg.content {
                        MessageContent::Text { text, .. } => {
                            text.lines().next().unwrap_or(text).trim().to_string()
                        }
                        MessageContent::Media { caption, .. }
                        | MessageContent::Album { caption, .. } => {
                            caption.clone().unwrap_or_else(|| "Media".to_string())
                        }
                        _ => msg.sender_name.clone(),
                    };
                    let reply_snip = self
                        .messages
                        .get(msg_idx + 1)
                        .filter(|next| next.direction == MessageDirection::Incoming)
                        .map(|next| match &next.content {
                            MessageContent::Text { text, .. } => {
                                text.lines().take(2).collect::<Vec<_>>().join(" ")
                            }
                            _ => next.sender_name.clone(),
                        })
                        .unwrap_or_default();
                    Some((msg_id, title_snip, reply_snip))
                })
        } else {
            None
        };
        let tick_base_rgb = if is_dark { 0xFFFFFF_u32 } else { 0x141414_u32 };

        let mut rail_col = div()
            .id("openbot-scroll-rail")
            .absolute()
            .right(px(4.0))
            .top(px(48.0))
            .bottom(px(48.0))
            .w(px(22.0))
            .flex()
            .flex_col()
            .items_end()
            .justify_center()
            .gap(px(5.0))
            .pr(px(4.0))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.scroll_rail_hovered = *hovered;
                if !*hovered {
                    this.scroll_rail_hovered_turn_idx = None;
                }
                cx.notify();
            }));

        for (idx, &(_, id_jump)) in sampled.iter().enumerate() {
            let dist = hovered_idx.map(|h| h.abs_diff(idx));
            let (tick_w, alpha) = match dist {
                Some(0) => (sr_layout.wave_widths_px[4], 0.95_f32),
                Some(1) => (sr_layout.wave_widths_px[3], 0.56),
                Some(2) => (sr_layout.wave_widths_px[2], 0.38),
                _ if rail_hovered => (sr_layout.wave_widths_px[1], 0.26),
                _ => (sr_layout.wave_widths_px[0], 0.18),
            };
            rail_col = rail_col.child(
                div()
                    .id(("scroll-rail-tick", idx))
                    .h(px(6.0))
                    .w(px(18.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_end()
                    .on_hover(cx.listener(move |this, h: &bool, _, cx| {
                        if *h {
                            this.scroll_rail_hovered = true;
                            this.scroll_rail_hovered_turn_idx = Some(idx);
                        } else if this.scroll_rail_hovered_turn_idx == Some(idx) {
                            this.scroll_rail_hovered_turn_idx = None;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.jump_to_message(id_jump);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(tick_w))
                            .h(px(sr_layout.tick_px))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(tick_base_rgb, alpha)),
                    ),
            );
        }

        Some(
            div()
                .absolute()
                .inset_0()
                .child(rail_col)
                .when_some(tooltip_entry, |el, (_mid, title_snip, reply_snip)| {
                    el.child(
                        div()
                            .id("openbot-scroll-rail-tooltip")
                            .absolute()
                            .right(px(30.0))
                            .top(px(64.0))
                            .w(px(260.0))
                            .max_w(px(300.0))
                            .p(px(10.0))
                            .rounded(px(12.0))
                            .bg(ob.bg_surface_raised())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .shadow(self.palette.popover_shadows())
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(title_snip),
                            )
                            .when(!reply_snip.is_empty(), |col| {
                                col.child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(reply_snip),
                                )
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_apple_sticky_date(&self, date_lbl: String, top_px: f32) -> AnyElement {
        div()
            .absolute()
            .top(px(top_px))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(10.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(
                        self.palette.stage_bg,
                        0.86,
                    ))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_secondary))
                    .child(date_lbl),
            )
            .into_any_element()
    }
}

/// Computes a cosine-pulsed opacity in `[min_alpha, 1.0]` driven by wall time and schedules
/// a low-power throttled view tick at `target_fps` (completely paused when window is unfocused),
/// replacing continuous 60-120 Hz GPUI `.with_animation(...).repeat()` loops.
pub(crate) fn compute_low_power_pulse_opacity(
    now_ms: u64,
    period_ms: u64,
    min_alpha: f32,
    target_fps: u32,
    window: &Window,
    cx: &mut App,
) -> f32 {
    if !window.is_window_active() {
        return 1.0;
    }
    crate::components::bloub_avatar::live_avatar::schedule_throttled_window_frame(
        window, cx, target_fps,
    );
    let p = period_ms.max(1);
    let phase = ((now_ms % p) as f32) / (p as f32);
    let wave = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
    (min_alpha + (1.0 - min_alpha) * wave).clamp(0.0, 1.0)
}

impl Default for ConversationStage {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for ConversationStage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _frame_probe = super::FrameProbe::start("conversation_stage");
        let evicted_assist_images =
            super::stage::cards::bot_assist_card::drain_evicted_assist_card_images();
        if !evicted_assist_images.is_empty() {
            crate::ui::defer_drop_exclusive_images(window, evicted_assist_images);
        }
        crate::ui::defer_drop_evicted_render_images(window);
        if self.focus_handle.is_none() {
            self.focus_handle = Some(cx.focus_handle());
        }
        let focus = self.focus_handle.clone().unwrap();

        let has_active_chat = self.active_chat_id.is_some();
        let total_msgs = self.messages.len();
        self.sync_measured_row_heights();
        if self.row_height_cache.is_dirty() || self.row_height_cache.len() != total_msgs {
            self.row_height_cache.rebuild_prefix_sums(&self.messages);
        }
        if self.is_at_bottom() {
            self.unread_incoming_count = 0;
        }

        let viewport_h = self.effective_viewport_height();
        let raw_scroll_top = f32::from(-self.scroll_handle.offset().y).max(0.0);
        let overscan_px = 280.0;
        let (start_idx, end_idx) = if total_msgs <= 24 {
            (0, total_msgs.saturating_sub(1))
        } else {
            let max_scroll_top = (self.row_height_cache.total_height + 60.0 - viewport_h).max(0.0);
            let effective_scroll_top = raw_scroll_top.min(max_scroll_top);
            self.row_height_cache.visible_range(
                effective_scroll_top,
                viewport_h,
                overscan_px,
                total_msgs,
            )
        };
        let top_spacer_height = if start_idx > 0 && !self.row_height_cache.is_empty() {
            let clamped = (start_idx - 1).min(self.row_height_cache.len() - 1);
            self.row_height_cache.prefix_sum(clamped).unwrap_or(0.0)
        } else {
            0.0
        };
        let bottom_spacer_height =
            if end_idx < total_msgs.saturating_sub(1) && !self.row_height_cache.is_empty() {
                let clamped = end_idx.min(self.row_height_cache.len() - 1);
                (self.row_height_cache.total_height
                    - self.row_height_cache.prefix_sum(clamped).unwrap_or(0.0))
                .max(0.0)
            } else {
                0.0
            };

        let highlight_paint = self.highlight_manager.paint_state(stage_now_ms());
        let is_group_chat = self.is_effective_group_chat();
        let can_block_peer = !is_group_chat && !self.is_saved_messages;
        let is_apple = self.palette.is_apple_style();
        let stage_w = self.effective_stage_width();

        // OC-F32: Synchronize FollowMachine, narrow <768px reading anchor, Session HUD, and isolated 1s clock.
        let _ = self.sync_follow_on_scroll();
        if (stage_w - self.last_viewport_width_px).abs() >= 1.0 {
            let _ = self.handle_viewport_resize(stage_w);
        }
        if !self.active_model_label.is_empty()
            && self.session_hud.model_label != self.active_model_label
        {
            self.session_hud.set_model(
                self.active_provider_name.clone(),
                self.active_model_label.clone(),
            );
        }
        if let Some(ctx_usage) = &self.context_usage {
            self.session_hud
                .update_context(ctx_usage.used_tokens, ctx_usage.window_tokens);
        }

        if self.streaming_reveal_target.is_some()
            && !self.reduced_motion
            && self.line_reveal.needs_animation_frame()
            && !self.streaming_reveal_ticker_active
        {
            self.ensure_streaming_reveal_ticker(cx);
        }

        self.measured_text_runs.borrow_mut().clear();
        let message_rows = if is_apple {
            self.build_visible_message_rows_apple(
                start_idx,
                end_idx,
                is_group_chat,
                stage_w,
                highlight_paint,
                window,
                cx,
            )
        } else {
            self.build_visible_message_rows(
                start_idx,
                end_idx,
                is_group_chat,
                stage_w,
                highlight_paint,
                window,
                cx,
            )
        };
        let pinned_info = self.pinned_banner_info();
        let pinned_entries = self.pinned_popover_entries();
        let show_top_chrome = has_active_chat
            || total_msgs > 0
            || self.show_bot_start_bar
            || self.bot_description_card.is_some();
        let sticky_date_pill = if is_apple {
            if raw_scroll_top > 24.0 {
                self.sticky_date_label(start_idx)
                    .map(|lbl| self.render_apple_sticky_date(lbl, 10.0))
            } else {
                None
            }
        } else {
            self.sticky_date_label(start_idx)
                .map(|lbl| self.render_sticky_date_pill(lbl))
        };
        let toast_pill = self
            .toast_banner
            .clone()
            .map(|toast| self.render_toast_banner_pill(toast, cx));
        let drag_overlay = self
            .drag_area
            .is_active()
            .then(|| self.render_drag_area_overlay());
        let show_jump_to_latest_pill =
            has_active_chat && total_msgs > 0 && self.show_jump_to_latest_pill();
        let show_scroll_fab = has_active_chat
            && total_msgs > 0
            && !show_jump_to_latest_pill
            && (!self.is_at_bottom() || self.unread_incoming_count > 0);
        let accent_hex = self.palette.accent;

        let bounds_probe_cell = self.stage_bounds_probe.clone();
        let transcript_probe_cell = self.transcript_bounds_probe.clone();
        let drag_weak_move = cx.weak_entity();
        let drag_weak_up = cx.weak_entity();
        let selection_drag_observer = TextSelectionDragObserver::new(
            self.text_selection_dragging_flag.clone(),
            Rc::new(move |ev: &MouseMoveEvent, _window, app| {
                let _ = drag_weak_move.update(app, |this, view_cx| {
                    this.handle_text_selection_mouse_move(ev, view_cx);
                });
            }),
            Rc::new(move |ev: &MouseUpEvent, window, app| {
                let deferred_click = drag_weak_up
                    .update(app, |this, view_cx| {
                        this.finish_text_selection_mouse_up(ev.position, view_cx)
                    })
                    .ok()
                    .flatten();
                if let Some(click_cb) = deferred_click {
                    click_cb(window, app);
                }
            }),
        );
        let mut root = div()
            .id("conversation-stage-root")
            .track_focus(&focus)
            .key_context("ConversationStage")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.handle_stage_key_down(event, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = false;
                    if this.reaction_picker_msg_id.is_some() {
                        this.reaction_picker_msg_id = None;
                        changed = true;
                    }
                    if this.clear_text_selection() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .drag_over::<gpui::ExternalPaths>(move |style, _paths: &gpui::ExternalPaths, _, _| {
                style.border_2().border_color(rgb(accent_hex))
            })
            .on_drop::<gpui::ExternalPaths>(cx.listener(
                |this, paths: &gpui::ExternalPaths, _, cx| {
                    let dropped: Vec<PathBuf> = paths.paths().to_vec();
                    if !dropped.is_empty() {
                        let strings: Vec<String> =
                            dropped.iter().map(|p| p.display().to_string()).collect();
                        let (_zone, _) = this.drag_area.drop_files(strings, false);
                        this.pending_dropped_paths = Some(dropped);
                        let toast_msg = crate::i18n::tr_str(
                            &this.lang_id,
                            "已添加拖入文件为附件",
                            "Dropped files ready to attach",
                        )
                        .to_string();
                        this.show_toast_banner(toast_msg, cx);
                    }
                },
            ))
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .bg(rgb(if is_apple {
                self.palette.stage_bg
            } else {
                self.palette.history_bg
            }))
            .flex()
            .flex_col()
            .child(selection_drag_observer)
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        bounds_probe_cell.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );

        if is_apple {
            // UI-F09: Solid flex-flow top chrome (ZERO overlap with scrolling messages!).
            // When desktop shell hosts the 38px ConversationHeader in #app-shell-top-chrome-strip,
            // only mount #stage-multiselect-bar here if multi-select is active; otherwise mount
            // the full 38px solid flex-flow ConversationHeader cleanly above transcript.
            let in_multiselect = self.select_mode_active || !self.selected_message_ids.is_empty();
            if in_multiselect {
                let header_tiles = (!self.group_member_tiles.is_empty())
                    .then_some(self.group_member_tiles.as_slice());
                root = root.child(render_stage_top_bar_with_group_ext(
                    self.active_chat_id,
                    &self.chat_title,
                    &self.chat_subtitle,
                    &self.chat_avatar_initials,
                    self.chat_avatar_url.as_deref(),
                    self.active_fabushi_bot.as_ref(),
                    self.is_bot_chat,
                    is_group_chat,
                    header_tiles,
                    &self.bot_activity_state,
                    self.select_mode_active,
                    self.selected_message_ids.len(),
                    self.message_ttl_seconds,
                    self.search_open,
                    &self.search_query,
                    self.search_match_cursor,
                    self.search_match_ids.len(),
                    self.is_inspector_open,
                    self.is_bot_companion_open,
                    self.more_menu_open,
                    self.no_forwards,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| this.handle_topbar_action(action, cx),
                ));
            } else if !self.external_header_hosted && show_top_chrome {
                let header_tiles = (!self.group_member_tiles.is_empty())
                    .then_some(self.group_member_tiles.as_slice());
                let props = OpenBotHeaderProps {
                    chat_id: self.active_chat_id,
                    title: &self.chat_title,
                    subtitle: &self.chat_subtitle,
                    initials: &self.chat_avatar_initials,
                    avatar_url: self.chat_avatar_url.as_deref(),
                    active_fabushi_bot: self.active_fabushi_bot.as_ref(),
                    is_bot_chat: self.is_bot_chat,
                    is_group_chat,
                    group_member_tiles: header_tiles,
                    group_member_briefs: &self.group_member_briefs,
                    bot_activity_state: &self.bot_activity_state,
                    active_thread_id: self.active_thread_id.as_deref(),
                    thread_tabs: &self.thread_tabs,
                    thread_tab_menu_id: self.thread_tab_menu_id.as_deref(),
                    active_model_label: &self.active_model_label,
                    active_thinking_effort: &self.active_thinking_effort,
                    model_picker_open: self.model_picker_open,
                    pinned_count: pinned_entries.len(),
                    pinned_popover_open: self.pinned_popover_open,
                    search_open: self.search_open,
                    more_menu_open: self.more_menu_open,
                    side_panel_open: self.is_inspector_open || self.is_bot_companion_open,
                    right_panel_slot_open: false,
                    external_hosted: false,
                    available_width_px: stage_w,
                    is_isolated_lock: is_group_chat && self.is_channel_isolated,
                    is_archived: self.is_archived_chat,
                    provider_connected: self.provider_connected,
                    pending_model_badge: self.pending_model_badge.as_deref(),
                    reduced_motion: self.reduced_motion,
                    window_glass: self.window_glass,
                    sidebar_closed: false,
                    topbar_controls_right_edge_px: 0.0,
                    message_ttl_seconds: self.message_ttl_seconds,
                };
                root = root.child(render_openbot_conversation_header(
                    &props,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| this.handle_topbar_action(action, cx),
                ));
            }
        } else {
            let mut top_chrome_children: Vec<AnyElement> = Vec::new();
            if show_top_chrome {
                let header_tiles = (!self.group_member_tiles.is_empty())
                    .then_some(self.group_member_tiles.as_slice());
                top_chrome_children.push(render_stage_top_bar_with_group_ext(
                    self.active_chat_id,
                    &self.chat_title,
                    &self.chat_subtitle,
                    &self.chat_avatar_initials,
                    self.chat_avatar_url.as_deref(),
                    self.active_fabushi_bot.as_ref(),
                    self.is_bot_chat,
                    is_group_chat,
                    header_tiles,
                    &self.bot_activity_state,
                    self.select_mode_active,
                    self.selected_message_ids.len(),
                    self.message_ttl_seconds,
                    self.search_open,
                    &self.search_query,
                    self.search_match_cursor,
                    self.search_match_ids.len(),
                    self.is_inspector_open,
                    self.is_bot_companion_open,
                    self.more_menu_open,
                    self.no_forwards,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| this.handle_topbar_action(action, cx),
                ));
                if self.search_open {
                    top_chrome_children.push(render_stage_search_bar(
                        &self.search_query,
                        self.search_match_cursor,
                        self.search_match_ids.len(),
                        self.active_side_panel_width_px,
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, action, cx| this.handle_topbar_action(action, cx),
                    ));
                    let is_zh = self.lang_id.starts_with("zh");
                    let sender_lbl = self
                        .search_filter_sender_id
                        .and_then(|sid| {
                            self.search_sender_candidates
                                .iter()
                                .find(|(id, _)| *id == sid)
                                .map(|(_, name)| name.clone())
                                .or_else(|| Some(format!("#{sid}")))
                        })
                        .unwrap_or_default();
                    let date_lbl = self.search_filter_date_preset.label(is_zh);
                    let media_lbl = self.search_filter_media_type.as_deref().unwrap_or("");
                    let has_filters = self.search_filter_sender_id.is_some()
                        || self.search_filter_date_preset != InChatDateFilter::Any
                        || self.search_filter_media_type.is_some();
                    top_chrome_children.push(
                        crate::views::stage::stage_bars::render_stage_search_filter_strip(
                            &sender_lbl,
                            date_lbl,
                            media_lbl,
                            has_filters,
                            self.active_side_panel_width_px,
                            &self.palette,
                            &self.lang_id,
                            cx,
                            |this, action, cx| this.handle_topbar_action(action, cx),
                        ),
                    );
                }
            }
            if let Some((snippet, sender, thumb, count, active_idx)) = pinned_info {
                top_chrome_children.push(render_pinned_banner_46px(
                    &snippet,
                    &sender,
                    thumb.as_deref(),
                    count,
                    active_idx,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| this.handle_topbar_action(action, cx),
                ));
            }
            for child in top_chrome_children.drain(..) {
                root = root.child(child);
            }
        }

        let bot_desc_card = if self.draft_side_chat || self.active_thread_id.is_some() {
            None
        } else {
            self.bot_description_card.as_ref().map(|desc| {
                let card_bg = if is_apple {
                    self.palette.card_surface_rgba()
                } else {
                    TdesktopThemePalette::rgba_with_alpha(self.palette.card_bg, 0.96)
                };
                let body_text = if desc.trim().is_empty() {
                    crate::i18n::tr_str(
                        &self.lang_id,
                        "点击下方开始使用此机器人。",
                        "Tap Start below to begin.",
                    )
                    .to_string()
                } else {
                    desc.clone()
                };
                let mut card = div()
                    .w(px(340.0))
                    .max_w(px(380.0))
                    .px(px(18.0))
                    .py(px(14.0))
                    .rounded(px(14.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(if is_apple {
                        self.palette.separator_rgba()
                    } else {
                        rgb(self.palette.border_fg).into()
                    })
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(self.palette.text_primary))
                            .child(crate::i18n::tr_str(
                                &self.lang_id,
                                "它能做什么？",
                                "What can this bot do?",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(relative(1.45))
                            .text_color(rgb(self.palette.text_primary))
                            .child(body_text),
                    );
                card = if is_apple {
                    card.shadow(self.palette.popover_shadows())
                } else {
                    card.shadow_sm()
                };
                div()
                    .id("stage-bot-description-card")
                    .w_full()
                    .my(px(16.0))
                    .flex()
                    .justify_center()
                    .child(card)
                    .into_any_element()
            })
        };

        let stage_now = stage_now_ms();
        let streaming_cursor_opacity = if self.streaming_bot_draft.is_some() {
            compute_low_power_pulse_opacity(stage_now, 850, 0.25, 4, window, cx)
        } else {
            1.0
        };
        let thinking_presentation = self.resolve_thinking_presentation(stage_now as i64);
        let active_room_live = (thinking_presentation == StageThinkingPresentation::RoomFloor)
            .then(|| self.active_room_agent_state(stage_now as i64).cloned())
            .flatten();
        let channel_shimmer_opacity = if active_room_live.is_some() {
            compute_low_power_pulse_opacity(stage_now, 2250, 0.55, 6, window, cx)
        } else {
            1.0
        };
        let bot_activity_shimmer_opacity =
            if thinking_presentation == StageThinkingPresentation::BotActivity && is_apple {
                let elapsed_secs = self
                    .bot_activity_started_at_ms
                    .map(|s| stage_now.saturating_sub(s) / 1000)
                    .unwrap_or(0);
                let has_live_steps = !self.live_agent_steps.is_empty();
                let act_layout = compute_agent_activity_layout(
                    true,
                    elapsed_secs,
                    !has_live_steps,
                    self.reduced_motion,
                );
                act_layout
                    .shimmer_active
                    .then(|| compute_low_power_pulse_opacity(stage_now, 2250, 0.48, 6, window, cx))
            } else {
                None
            };

        let transcript = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        transcript_probe_cell.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(if is_apple {
                render_openbot_stage_backdrop(&self.palette, self.chat_bg_tint_hex.as_deref())
            } else {
                render_themed_wallpaper(&self.palette)
            })
            .child(
                div()
                    .id("stage-messages-scroll")
                    .relative()
                    .size_full()
                    .px(px(12.0))
                    .pt(px(if is_apple && !self.compact_floating_overlay {
                        if self.top_chrome_avatar_hosted {
                            if self.is_bot_chat || self.active_fabushi_bot.is_some() {
                                MUSE_STAGE_TOP_CHROME_BOT_SCRIM_HEIGHT_PX
                            } else {
                                MUSE_STAGE_TOP_CHROME_PEER_SCRIM_HEIGHT_PX
                            }
                        } else if self.is_bot_chat || self.active_fabushi_bot.is_some() {
                            MUSE_STAGE_BOT_HEADER_HEIGHT_PX
                        } else {
                            104.0
                        }
                    } else {
                        14.0
                    }))
                    .pb(px(if is_apple { 34.0 } else { 46.0 }))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            let mut changed = false;
                            if this.side_chats_popover_open {
                                this.dismiss_side_chats_popover();
                                changed = true;
                            }
                            if this.reaction_picker_msg_id.is_some() {
                                this.reaction_picker_msg_id = None;
                                changed = true;
                            }
                            if this.clear_text_selection() {
                                changed = true;
                            }
                            if changed {
                                cx.notify();
                            }
                        }),
                    )
                    .flex()
                    .flex_col()
                    .when(!has_active_chat && total_msgs == 0 && bot_desc_card.is_none(), |el| {
                        if self.is_loading_workspace {
                            el.child(render_syncing_workspace_placeholder(&self.palette, &self.lang_id))
                        } else if !self.is_authenticated {
                            el.child(render_guest_welcome_stage(
                                &self.palette,
                                &self.lang_id,
                                self.on_login_requested.clone(),
                            ))
                        } else {
                            el.child(render_empty_no_chat_pill(&self.palette, &self.lang_id))
                        }
                    })
                    .when(has_active_chat && total_msgs == 0 && bot_desc_card.is_none(), |el| {
                        if self.is_loading_history {
                            el.child(render_loading_history_skeleton(&self.palette, &self.lang_id))
                        } else if is_apple && !self.compact_floating_overlay {
                            // Muse / Apple Messages style already renders the single centered floating avatar
                            // at the top of the canvas; keep empty chats and draft side chats cleanly blank.
                            el
                        } else if is_apple && is_group_chat {
                            let header_tiles = (!self.group_member_tiles.is_empty())
                                .then_some(self.group_member_tiles.as_slice());
                            el.child(render_openbot_channel_empty_state(
                                self.active_chat_id.unwrap_or(0),
                                &self.chat_title,
                                &self.chat_subtitle,
                                self.chat_avatar_url.as_deref(),
                                header_tiles,
                                &self.group_member_briefs,
                                &self.palette,
                                &self.lang_id,
                            ))
                        } else if is_apple && (self.is_bot_chat || self.active_fabushi_bot.is_some()) {
                            el.child(render_openbot_agent_empty_state(
                                self.active_chat_id.unwrap_or(0),
                                &self.chat_title,
                                self.bot_description_card.as_deref(),
                                self.active_fabushi_bot.as_ref(),
                                &self.palette,
                                &self.lang_id,
                            ))
                        } else {
                            el.child(render_empty_history_placeholder(&self.palette, &self.lang_id))
                        }
                    })
                    .when_some(bot_desc_card, |el, card| el.child(card))
                    .when(top_spacer_height > 0.0, |el| {
                        el.child(div().id("stage-top-spacer").w_full().h(px(top_spacer_height)).flex_shrink_0())
                    })
                    .children(message_rows)
                    .when_some(self.streaming_bot_draft.clone(), |el, (draft_bot_uid, draft_text)| {
                        let is_zh = self.lang_id.starts_with("zh");
                        let badge = if is_zh { "正在流式回复..." } else { "Streaming..." };
                        let bg_col = rgb(self.palette.msg_in_bg);
                        let fg_col = rgb(self.palette.text_primary);
                        let accent_col = rgb(self.palette.accent);
                        let cursor_el = div()
                            .id(SharedString::from(format!("streaming-draft-cursor-{draft_bot_uid}")))
                            .text_size(px(13.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(accent_col)
                            .opacity(streaming_cursor_opacity)
                            .child("▍");
                        el.child(
                            div()
                                .id("stage-streaming-bot-draft-bubble")
                                .w_full()
                                .px(px(16.0))
                                .py(px(6.0))
                                .flex_shrink_0()
                                .flex()
                                .justify_start()
                                .child(
                                    div()
                                        .max_w(px(540.0))
                                        .min_w(px(160.0))
                                        .px(px(14.0))
                                        .py(px(10.0))
                                        .rounded(px(14.0))
                                        .bg(bg_col)
                                        .border_1()
                                        .border_color(TdesktopThemePalette::rgba_with_alpha(
                                            self.palette.accent,
                                            0.35,
                                        ))
                                        .flex()
                                        .flex_col()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(accent_col)
                                                        .child(badge),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_end()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .text_color(fg_col)
                                                        .child(draft_text),
                                                )
                                                .child(cursor_el),
                                        ),
                                ),
                        )
                    })
                    .when_some(
                        active_room_live,
                        |el, live| {
                            let is_dark = self.palette.mode.is_dark();
                            let ob = self.palette.openbot_palette();
                            let lang = self.lang_id.as_str();
                            let is_zh = lang.starts_with("zh");
                            let speaker_name =
                                self.resolve_floor_speaker_label(live.current_speaker.as_deref());
                            let seed_hash = speaker_name
                                .bytes()
                                .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
                            let hue_name = TdesktopThemePalette::bot_hue_name_for_id(seed_hash);
                            let (_, _, speaker_fg) =
                                TdesktopThemePalette::bot_hue_colors(hue_name, is_dark);
                            let handoff_trail = live.format_handoff_trail(lang);
                            let elapsed_secs = self
                                .bot_activity_started_at_ms
                                .map(|s| stage_now.saturating_sub(s) / 1000)
                                .unwrap_or(0);
                            let has_live_bot_activity = !self.bot_activity_state.is_empty()
                                && !self.bot_activity_state.eq_ignore_ascii_case("idle");
                            let status_suffix = if has_live_bot_activity {
                                self.format_bot_activity_label()
                            } else if is_zh {
                                "正在思考…".to_string()
                            } else {
                                "is thinking…".to_string()
                            };
                            let mut workers: Vec<String> = vec![speaker_name.clone()];
                            if let Some((ref from_a, ref to_a, _, _)) = live.last_handoff {
                                let from_label = self.resolve_floor_speaker_label(Some(from_a));
                                let to_label = self.resolve_floor_speaker_label(Some(to_a));
                                if !workers.iter().any(|w| w == &from_label) {
                                    workers.push(from_label);
                                }
                                if !workers.iter().any(|w| w == &to_label) {
                                    workers.push(to_label);
                                }
                            }
                            let shown_workers: Vec<&String> = workers.iter().take(3).collect();
                            let worker_slot_px = 36.0_f32;
                            let worker_widths = vec![worker_slot_px; shown_workers.len()];
                            let worker_overlaps: Vec<f32> = (0..shown_workers.len())
                                .map(|i| if i == 0 { 0.0 } else { -10.0 })
                                .collect();
                            let worker_row =
                                crate::components::bloub_avatar::compute_overlapping_avatar_row_layout(
                                    &worker_widths,
                                    &worker_overlaps,
                                );
                            let avatar_stack = div()
                                .relative()
                                .w(px(worker_row.total_width_px))
                                .h(px(worker_slot_px))
                                .flex_shrink_0()
                                .children(shown_workers.into_iter().enumerate().map(|(i, name)| {
                                    let left_px = worker_row.slot_lefts_px[i];
                                    let h = name
                                        .bytes()
                                        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
                                    let (_, hue, color) = normalize_fabushi_plush_spec(
                                        "",
                                        TdesktopThemePalette::bot_hue_name_for_id(h),
                                    );
                                    div()
                                        .absolute()
                                        .left(px(left_px))
                                        .top(px(0.0))
                                        .w(px(worker_slot_px))
                                        .h(px(worker_slot_px))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(ob.bg_canvas())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(crate::components::avatar::render_plush_bot_avatar_interactive(
                                            format!(
                                                "stage-channel-worker:{}:{i}:{}",
                                                self.active_chat_id.unwrap_or(0),
                                                name
                                            ),
                                            None,
                                            name,
                                            None,
                                            None,
                                            hue,
                                            color.as_deref(),
                                            32.0,
                                            fabushi_ui_specs::contracts::avatar::AvatarMood::Working,
                                            None,
                                            false,
                                            crate::components::bloub_avatar::AvatarMotionMode::Hover,
                                            false,
                                            None,
                                            self.palette.mode.is_dark(),
                                        ))
                                }));
                            let shimmer_row = div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .opacity(channel_shimmer_opacity)
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(speaker_fg))
                                        .child(speaker_name),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(status_suffix),
                                )
                                .when(elapsed_secs >= 5, |r| {
                                    r.child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_dim())
                                            .child(format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60)),
                                    )
                                });
                            el.child(
                                div()
                                    .id("stage-sand-activity-line")
                                    .w_full()
                                    .px(px(16.0))
                                    .pt(px(10.0))
                                    .pb(px(6.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(avatar_stack)
                                    .child(shimmer_row)
                                    .when_some(handoff_trail, |row, trail| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_dim())
                                                .child(format!("· {trail}")),
                                        )
                                    })
                                    .when(live.queued_count > 0, |row| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_dim())
                                                .child(if is_zh {
                                                    format!("· +{} 排队", live.queued_count)
                                                } else {
                                                    format!("· +{} queued", live.queued_count)
                                                }),
                                        )
                                    }),
                            )
                        },
                    )
                    .when(
                        thinking_presentation == StageThinkingPresentation::BotActivity,
                        |el| {
                            let status_label = self.format_bot_activity_label();
                            let is_dark = self.palette.mode.is_dark();
                            if is_apple {
                                let ob = self.palette.openbot_palette();
                                let elapsed_secs = self
                                    .bot_activity_started_at_ms
                                    .map(|s| stage_now.saturating_sub(s) / 1000)
                                    .unwrap_or(0);
                                let has_live_steps = !self.live_agent_steps.is_empty();
                                let has_specific_detail = self
                                    .bot_activity_detail
                                    .as_deref()
                                    .is_some_and(|d| !d.trim().is_empty());
                                let act_layout = compute_agent_activity_layout(
                                    true,
                                    elapsed_secs,
                                    !has_live_steps,
                                    self.reduced_motion,
                                );
                                // Keep ONLY the top header avatar animated; show the 3-dot felt-ball
                                // hopping pill here (matching the sidebar working badge animation).
                                let thinking_dots =
                                    crate::components::bloub_avatar::render_live_working_balls_pill(
                                        is_dark,
                                        self.reduced_motion,
                                        1.0,
                                    )
                                    .id("stage-bot-thinking-dots");
                                let show_meta_row =
                                    has_live_steps || act_layout.elapsed_visible || has_specific_detail;
                                let steps_open = self.bot_activity_steps_expanded;
                                let hover_bg = ob.hover();
                                let shimmer_label: AnyElement = if let Some(alpha) = bot_activity_shimmer_opacity {
                                    div()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .opacity(alpha)
                                        .child(status_label)
                                        .into_any_element()
                                } else {
                                    div()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .child(status_label)
                                        .into_any_element()
                                };
                                el.child(
                                    div()
                                        .id("stage-bot-thinking-indicator")
                                        .w_full()
                                        .px(px(16.0))
                                        .pt(px(12.0))
                                        .pb(px(8.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .items_start()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(thinking_dots)
                                                .when(show_meta_row, |row| {
                                                    row.child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .overflow_hidden()
                                                            .child(shimmer_label)
                                                            .when(act_layout.elapsed_visible, |r| {
                                                                r.child(
                                                                    div()
                                                                        .text_size(px(12.0))
                                                                        .text_color(ob.text_dim())
                                                                        .child(format!(
                                                                            "{}:{:02}",
                                                                            elapsed_secs / 60,
                                                                            elapsed_secs % 60
                                                                        )),
                                                                )
                                                            })
                                                            .when(has_live_steps, |r| {
                                                                r.child(
                                                                    div()
                                                                        .id("stage-live-steps-toggle")
                                                                        .h(px(22.0))
                                                                        .px(px(6.0))
                                                                        .rounded(px(6.0))
                                                                        .hover(move |s| s.bg(hover_bg))
                                                                        .cursor_pointer()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap(px(3.0))
                                                                        .on_mouse_down(
                                                                            MouseButton::Left,
                                                                            cx.listener(|this, _, _, cx| {
                                                                                cx.stop_propagation();
                                                                                this.bot_activity_steps_expanded =
                                                                                    !this.bot_activity_steps_expanded;
                                                                                cx.notify();
                                                                            }),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_size(px(11.5))
                                                                                .text_color(ob.text_dim())
                                                                                .child(format!(
                                                                                    "{}",
                                                                                    self.live_agent_steps.len()
                                                                                )),
                                                                        )
                                                                        .child(openbot_stage_icon(
                                                                            if steps_open {
                                                                                OpenBotStageIcon::ChevronDown
                                                                            } else {
                                                                                OpenBotStageIcon::ChevronRight
                                                                            },
                                                                            11.5,
                                                                            ob.text_dim(),
                                                                        )),
                                                                )
                                                            }),
                                                    )
                                                }),
                                        )
                                        .when(has_live_steps && steps_open, |col| {
                                            col.child(
                                                div().pl(px(52.0)).w_full().child(
                                                    render_openbot_agent_step_list(
                                                        0,
                                                        &self.live_agent_steps,
                                                        &self.palette,
                                                        &self.lang_id,
                                                    ),
                                                ),
                                            )
                                        }),
                                )
                            } else {
                                let thinking_dots =
                                    crate::components::bloub_avatar::render_live_working_balls_pill(
                                        is_dark,
                                        self.reduced_motion,
                                        1.0,
                                    )
                                    .id("stage-bot-thinking-dots");
                                el.child(
                                    div()
                                        .id("stage-bot-thinking-indicator")
                                        .px(px(14.0))
                                        .py(px(8.0))
                                        .mx(px(10.0))
                                        .my(px(4.0))
                                        .rounded(px(14.0))
                                        .bg(rgb(self.palette.card_bg))
                                        .border_1()
                                        .border_color(rgb(self.palette.border_fg))
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .child(thinking_dots)
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(self.palette.text_secondary))
                                                .child(status_label),
                                        ),
                                )
                            }
                        },
                    )
                    .when(
                        is_apple
                            && !self.is_bot_chat
                            && !self.is_group_chat
                            && self.active_fabushi_bot.is_none()
                            && self.active_chat_id.is_some(),
                        |el| {
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);
                            self.direct_dm.tick(now_ms);
                            let dm_snap = self.direct_dm.snapshot(&self.direct_dm_draft);
                            let ob_dm = self.palette.openbot_palette();
                            if dm_snap.typing_active {
                                el.child(
                                    div()
                                        .id("stage-direct-dm-typing-strip")
                                        .w_full()
                                        .max_w(px(dm_snap.stream_width_px))
                                        .mx_auto()
                                        .px(px(16.0))
                                        .py(px(4.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .w(px(dm_snap.online_dot_px))
                                                .h(px(dm_snap.online_dot_px))
                                                .rounded_full()
                                                .bg(ob_dm.success()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob_dm.text_muted())
                                                .child(crate::i18n::tr_str(
                                                    &self.lang_id,
                                                    "正在输入…",
                                                    "Typing...",
                                                )),
                                        ),
                                )
                            } else {
                                el
                            }
                        },
                    )
                    .when(
                        is_apple
                            && is_group_chat
                            && self.channel_activity.snapshot(stage_now_ms()).visible,
                        |el| {
                            let now_ms = stage_now_ms();
                            let snap = self.channel_activity.snapshot(now_ms);
                            let label_text = if self.lang_id.starts_with("zh") {
                                "正在工作"
                            } else if snap.worker_count > 1 {
                                "are working"
                            } else {
                                "is working"
                            };
                            el.child(
                                div()
                                    .id("stage-channel-activity-indicator")
                                    .w_full()
                                    .px(px(16.0))
                                    .pt(px(8.0))
                                    .pb(px(6.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .child(self.channel_activity.render(
                                        label_text,
                                        self.palette.mode.is_dark(),
                                        now_ms as f64 / 1000.0,
                                    )),
                            )
                        },
                    )
                    .when(bottom_spacer_height > 0.0, |el| {
                        el.child(div().id("stage-bottom-spacer").w_full().h(px(bottom_spacer_height)).flex_shrink_0())
                    }),
            )
            .when(
                is_apple
                    && has_active_chat
                    && !self.compact_floating_overlay
                    && !(self.select_mode_active || !self.selected_message_ids.is_empty()),
                |el| {
                    if self.top_chrome_avatar_hosted {
                        let scrim_h = if self.is_bot_chat || self.active_fabushi_bot.is_some() {
                            MUSE_STAGE_TOP_CHROME_BOT_SCRIM_HEIGHT_PX
                        } else {
                            MUSE_STAGE_TOP_CHROME_PEER_SCRIM_HEIGHT_PX
                        };
                        return el.child(render_muse_stage_top_fade_scrim(scrim_h, &self.palette));
                    }
                    let group_tiles = (!self.group_member_tiles.is_empty())
                        .then_some(self.group_member_tiles.as_slice());
                    let active_thread_label = self.active_thread_label();
                    let formatted_activity_label = (!self.bot_activity_state.trim().is_empty()
                        && !self.bot_activity_state.eq_ignore_ascii_case("idle"))
                    .then(|| self.format_bot_activity_label());
                    let muse_props = MuseStageHeaderProps {
                        chat_id: self.active_chat_id,
                        peer_user_id: self.peer_user_id,
                        title: &self.chat_title,
                        subtitle: &self.chat_subtitle,
                        initials: &self.chat_avatar_initials,
                        avatar_url: self.chat_avatar_url.as_deref(),
                        active_fabushi_bot: self.active_fabushi_bot.as_ref(),
                        is_bot_chat: self.is_bot_chat,
                        is_group_chat,
                        group_member_tiles: group_tiles,
                        group_member_briefs: &self.group_member_briefs,
                        group_header_members: &self.group_header_members,
                        bot_activity_state: &self.bot_activity_state,
                        bot_activity_label: formatted_activity_label.as_deref(),
                        active_thread_label,
                        draft_side_chat: self.draft_side_chat,
                        side_chats_open: self.side_chats_popover_open,
                        profile_popover_open: self.profile_popover_open,
                        hide_center_avatar: self.profile_popover_open
                            || self.profile_avatar_transition_hidden,
                        trigger_bounds_probe: Some(self.side_chats_trigger_bounds_probe.clone()),
                    };
                    el.child(render_muse_apple_stage_header(
                        &muse_props,
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, action, cx| this.handle_topbar_action(action, cx),
                    ))
                },
            )
            .when(is_apple && self.search_open, |el| {
                let _search_bar_snap = self.chat_search_bar_layout();
                let _backdrop_hex = self.resolved_backdrop_hex();
                let is_zh = self.lang_id.starts_with("zh");
                let sender_lbl = self
                    .search_filter_sender_id
                    .and_then(|sid| {
                        self.search_sender_candidates
                            .iter()
                            .find(|(id, _)| *id == sid)
                            .map(|(_, name)| name.clone())
                            .or_else(|| Some(format!("#{sid}")))
                    })
                    .unwrap_or_default();
                let date_lbl = self.search_filter_date_preset.label(is_zh);
                let media_lbl = self.search_filter_media_type.as_deref().unwrap_or("");
                let has_filters = self.search_filter_sender_id.is_some()
                    || self.search_filter_date_preset != InChatDateFilter::Any
                    || self.search_filter_media_type.is_some();
                el.child(render_stage_search_bar(
                    &self.search_query,
                    self.search_match_cursor,
                    self.search_match_ids.len(),
                    self.active_side_panel_width_px,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| this.handle_topbar_action(action, cx),
                ))
                .child(
                    crate::views::stage::stage_bars::render_stage_search_filter_strip(
                        &sender_lbl,
                        date_lbl,
                        media_lbl,
                        has_filters,
                        self.active_side_panel_width_px,
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, action, cx| this.handle_topbar_action(action, cx),
                    ),
                )
            })
            .when(is_apple, |el| {
                el.when_some(self.render_scroll_rail_minimap(cx), |d, rail| d.child(rail))
            })
            .when_some(sticky_date_pill, |el, pill| el.child(pill))
            .when_some(toast_pill, |el, pill| el.child(pill))
            .when(show_jump_to_latest_pill, |el| {
                let is_zh = self.lang_id.starts_with("zh");
                let pill_label = if self.unread_incoming_count > 0 {
                    if is_zh {
                        format!("跳到最新 ({})", self.unread_incoming_count)
                    } else {
                        format!("Jump to latest ({})", self.unread_incoming_count)
                    }
                } else if is_zh {
                    "跳到最新".to_string()
                } else {
                    "Jump to latest".to_string()
                };
                el.child(
                    div()
                        .id("stage-jump-to-latest-pill")
                        .absolute()
                        .bottom(px(16.0))
                        .right(px(18.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded_full()
                        .bg(rgb(self.palette.accent))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.jump_to_latest();
                            cx.notify();
                        }))
                        .child(pill_label),
                )
            })
            .when(show_scroll_fab, |el| {
                let unread = self.unread_incoming_count as u32;
                el.child(render_scroll_to_bottom_fab(unread, &self.palette, cx, |this, cx| {
                    this.jump_to_latest();
                    this.handle_topbar_action(TopBarUiAction::ScrollToBottom, cx);
                }))
            })
            .when_some(drag_overlay, |el, overlay| el.child(overlay));

        if self.is_saved_messages && !self.saved_tags.is_empty() {
            let is_zh = self.lang_id.starts_with("zh");
            let active_tag = self.active_saved_tag_filter.clone();
            let mut strip = div()
                .id("stage-saved-tags-strip")
                .w_full()
                .px(px(12.0))
                .py(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .overflow_x_hidden()
                .border_b_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(
                    self.palette.border_fg,
                    0.45,
                ))
                .bg(rgb(self.palette.topbar_bg));
            let all_active = active_tag.is_none();
            strip = strip.child(
                div()
                    .id("saved-tag-chip-all")
                    .px(px(10.0))
                    .py(px(3.5))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if all_active {
                        rgb(self.palette.accent).into()
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(self.palette.border_fg, 0.35)
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if all_active {
                        0xFFFFFF
                    } else {
                        self.palette.text_primary
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_saved_tag_filter = None;
                        cx.notify();
                    }))
                    .child(if is_zh { "全部" } else { "All" }),
            );
            for (idx, tag) in self.saved_tags.iter().enumerate() {
                let emoji = tag.emoji.clone();
                let is_sel = active_tag.as_deref() == Some(emoji.as_str());
                let label = match tag.title.as_deref().filter(|t| !t.trim().is_empty()) {
                    Some(t) => format!("{} {} ({})", tag.emoji, t, tag.message_count),
                    None => format!("{} {}", tag.emoji, tag.message_count),
                };
                strip = strip.child(
                    div()
                        .id(SharedString::from(format!("saved-tag-chip-{idx}")))
                        .px(px(10.0))
                        .py(px(3.5))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(if is_sel {
                            rgb(self.palette.accent).into()
                        } else {
                            TdesktopThemePalette::rgba_with_alpha(self.palette.border_fg, 0.35)
                        })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if is_sel {
                            0xFFFFFF
                        } else {
                            self.palette.text_primary
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.active_saved_tag_filter.as_deref() == Some(emoji.as_str()) {
                                this.active_saved_tag_filter = None;
                            } else {
                                this.active_saved_tag_filter = Some(emoji.clone());
                            }
                            cx.notify();
                        }))
                        .child(label),
                );
            }
            root = root.child(strip);
        }

        if !self.scheduled_messages.is_empty() || self.scheduled_queue_open {
            let is_zh = self.lang_id.starts_with("zh");
            let count = self.scheduled_messages.len();
            let toggle_lbl = if self.scheduled_queue_open {
                if is_zh {
                    format!("收起定时消息队列 ({count})")
                } else {
                    format!("Hide Scheduled Queue ({count})")
                }
            } else if is_zh {
                format!("🕐 {count} 条定时消息待发送 — 点击管理")
            } else {
                format!("🕐 {count} Scheduled Messages — Click to manage")
            };
            root = root.child(
                div()
                    .id("stage-scheduled-queue-bar")
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(
                        self.palette.accent,
                        0.12,
                    ))
                    .border_b_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                        self.palette.accent,
                        0.3,
                    ))
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.scheduled_queue_open = !this.scheduled_queue_open;
                        if this.scheduled_queue_open {
                            this.pending_scheduled_action = Some(ScheduledQueueUiAction::Refresh);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(self.palette.accent))
                            .child(toggle_lbl),
                    ),
            );
        }

        if self.scheduled_queue_open {
            let is_zh = self.lang_id.starts_with("zh");
            let mut drawer = div()
                .id("stage-scheduled-queue-drawer")
                .w_full()
                .max_h(px(220.0))
                .overflow_y_scroll()
                .px(px(12.0))
                .py(px(8.0))
                .bg(rgb(self.palette.card_bg))
                .border_b_1()
                .border_color(rgb(self.palette.border_fg))
                .flex()
                .flex_col()
                .gap(px(6.0));
            if self.scheduled_messages.is_empty() {
                drawer = drawer.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(if is_zh {
                            "当前会话暂无定时消息"
                        } else {
                            "No scheduled messages in this chat."
                        }),
                );
            } else {
                for item in &self.scheduled_messages {
                    let sid = item.scheduled_id;
                    let when_label = if item.send_when_online {
                        if is_zh {
                            "对方上线时发送".to_string()
                        } else {
                            "When Online".to_string()
                        }
                    } else {
                        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(item.scheduled_at_ms)
                            .map(|dt| {
                                dt.with_timezone(&chrono::Local)
                                    .format("%m-%d %H:%M")
                                    .to_string()
                            })
                            .unwrap_or_else(|| format!("ts:{}", item.scheduled_at_ms))
                    };
                    let repeat_tag = item.repeat_period_seconds.and_then(|sec| match sec {
                        86_400 => Some(if is_zh { "每日" } else { "Daily" }),
                        604_800 => Some(if is_zh { "每周" } else { "Weekly" }),
                        2_592_000 => Some(if is_zh { "每月" } else { "Monthly" }),
                        _ if sec > 0 => Some("Repeat"),
                        _ => None,
                    });
                    let mut meta_str = when_label;
                    if let Some(r) = repeat_tag {
                        meta_str.push_str(" · ");
                        meta_str.push_str(r);
                    }
                    if item.silent {
                        meta_str.push_str(if is_zh { " · 静音" } else { " · Silent" });
                    }
                    let body_preview = if item.text.trim().is_empty() {
                        "[Media]".to_string()
                    } else {
                        item.text.chars().take(72).collect()
                    };
                    drawer = drawer.child(
                        div()
                            .id(SharedString::from(format!("sched-item-{sid}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                self.palette.border_fg,
                                0.22,
                            ))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(rgb(self.palette.text_primary))
                                            .truncate()
                                            .child(body_preview),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(self.palette.text_secondary))
                                            .child(meta_str),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("sched-send-now-{sid}")))
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded(px(6.0))
                                            .bg(rgb(self.palette.accent))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xFFFFFF))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pending_scheduled_action =
                                                    Some(ScheduledQueueUiAction::SendNow(sid));
                                                cx.notify();
                                            }))
                                            .child(if is_zh { "立即发送" } else { "Send Now" }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("sched-edit-{sid}")))
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded(px(6.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                self.palette.border_fg,
                                                0.45,
                                            ))
                                            .text_size(px(11.0))
                                            .text_color(rgb(self.palette.text_primary))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pending_scheduled_action =
                                                    Some(ScheduledQueueUiAction::Edit(sid));
                                                cx.notify();
                                            }))
                                            .child(if is_zh { "编辑" } else { "Edit" }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("sched-del-{sid}")))
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded(px(6.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                self.palette.danger,
                                                0.16,
                                            ))
                                            .text_size(px(11.0))
                                            .text_color(rgb(self.palette.danger))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pending_scheduled_action =
                                                    Some(ScheduledQueueUiAction::Delete(sid));
                                                cx.notify();
                                            }))
                                            .child(if is_zh { "删除" } else { "Delete" }),
                                    ),
                            ),
                    );
                }
            }
            root = root.child(drawer);
        }

        if let (Some(_tid), None) = (self.active_topic_id, self.active_comments_thread.as_ref()) {
            let is_zh = self.lang_id.starts_with("zh");
            let topic_title = self.active_topic_title.clone().unwrap_or_else(|| {
                if is_zh {
                    "话题".into()
                } else {
                    "Topic".into()
                }
            });
            let dot_hex = self
                .active_topic_icon_color
                .filter(|&c| c != 0)
                .map(|c| c & 0x00FF_FFFF)
                .unwrap_or(self.palette.accent);
            root = root.child(
                div()
                    .id("stage-forum-topic-bar")
                    .w_full()
                    .h(px(36.0))
                    .flex_shrink_0()
                    .px(px(12.0))
                    .bg(rgb(self.palette.topbar_bg))
                    .border_b_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                        self.palette.border_fg,
                        0.55,
                    ))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(rgb(dot_hex)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(self.palette.text_primary))
                                    .truncate()
                                    .child(format!("# {topic_title}")),
                            )
                            .when(self.active_topic_closed, |el| {
                                el.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            self.palette.danger,
                                            0.16,
                                        ))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(self.palette.danger))
                                        .child(if is_zh { "已关闭" } else { "Closed" }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("stage-topic-edit-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        self.palette.border_fg,
                                        0.35,
                                    ))
                                    .text_size(px(11.5))
                                    .text_color(rgb(self.palette.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_stage_action =
                                            Some(StageAction::OpenEditActiveTopic);
                                        cx.notify();
                                    }))
                                    .child(if is_zh { "编辑话题" } else { "Edit Topic" }),
                            )
                            .child(
                                div()
                                    .id("stage-topic-all-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        self.palette.accent,
                                        0.16,
                                    ))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(self.palette.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_stage_action =
                                            Some(StageAction::ClearActiveTopic);
                                        cx.notify();
                                    }))
                                    .child(if is_zh { "全部话题" } else { "All Topics" }),
                            ),
                    ),
            );
        }

        if let Some(ref thread) = self.active_comments_thread {
            let is_zh = self.lang_id.starts_with("zh");
            let comments_count = thread.comments.len();
            let header_title = if is_zh {
                format!("评论 ({comments_count}) · {}", thread.channel_title)
            } else {
                format!("Comments ({comments_count}) · {}", thread.channel_title)
            };
            let post_preview = thread.post_preview.clone();
            let is_loading = thread.is_loading;
            let comment_items: Vec<AnyElement> = thread
                .comments
                .iter()
                .map(|cm| {
                    let body = match &cm.content {
                        MessageContent::Text { text, .. } => text.clone(),
                        MessageContent::Media { caption, .. } => {
                            caption.clone().unwrap_or_else(|| "[Media]".into())
                        }
                        _ => "[Media]".to_string(),
                    };
                    div()
                        .id(SharedString::from(format!("comment-item-{}", cm.id)))
                        .w_full()
                        .max_w(px(560.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .bg(rgb(self.palette.card_bg))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(
                            self.palette.border_fg,
                            0.45,
                        ))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(self.palette.accent))
                                        .child(cm.sender_name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(self.palette.text_secondary))
                                        .child(cm.timestamp.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(rgb(self.palette.text_primary))
                                .child(body),
                        )
                        .into_any_element()
                })
                .collect();

            root = root.child(
                div()
                    .id("stage-comments-thread-bar")
                    .w_full()
                    .h(px(40.0))
                    .flex_shrink_0()
                    .px(px(12.0))
                    .bg(rgb(self.palette.topbar_bg))
                    .border_b_1()
                    .border_color(rgb(self.palette.border_fg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("stage-comments-back-btn")
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                self.palette.accent,
                                0.14,
                            ))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(self.palette.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_comments_thread = None;
                                this.pending_stage_action = Some(StageAction::ClosePostComments);
                                cx.notify();
                            }))
                            .child(if is_zh {
                                "← 返回频道"
                            } else {
                                "← Back to Channel"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(self.palette.text_primary))
                            .truncate()
                            .child(header_title),
                    ),
            );
            root = root.child(
                div()
                    .id("stage-comments-thread-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_y_scroll()
                    .px(px(16.0))
                    .py(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(560.0))
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(10.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                self.palette.accent,
                                0.08,
                            ))
                            .border_l_2()
                            .border_color(rgb(self.palette.accent))
                            .text_size(px(12.5))
                            .text_color(rgb(self.palette.text_primary))
                            .child(post_preview),
                    )
                    .when(is_loading, |el| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(self.palette.text_secondary))
                                .child(if is_zh {
                                    "正在加载评论…"
                                } else {
                                    "Loading comments…"
                                }),
                        )
                    })
                    .when(!is_loading && comment_items.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(self.palette.text_secondary))
                                .child(if is_zh {
                                    "暂无评论，在下方输入框发表第一条评论。"
                                } else {
                                    "No comments yet. Write a reply below."
                                }),
                        )
                    })
                    .children(comment_items),
            );
        } else {
            root = root.child(transcript);
        }

        if self.is_channel_chat
            && !self.can_post_in_channel
            && self.active_comments_thread.is_none()
        {
            let is_zh = self.lang_id.starts_with("zh");
            let mute_lbl = if self.is_muted_chat {
                if is_zh { "取消静音" } else { "Unmute" }
            } else if is_zh {
                "静音通知"
            } else {
                "Mute"
            };
            let disc_opt = self.linked_discussion_chat_id;
            root = root.child(
                div()
                    .id("stage-channel-subscriber-bar")
                    .w_full()
                    .h(px(48.0))
                    .flex_shrink_0()
                    .px(px(16.0))
                    .bg(rgb(self.palette.composer_bg))
                    .border_t_1()
                    .border_color(rgb(self.palette.border_fg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .id("stage-channel-mute-btn")
                            .px(px(18.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .cursor_pointer()
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                self.palette.accent,
                                0.14,
                            ))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(self.palette.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pending_toggle_mute = true;
                                cx.notify();
                            }))
                            .child(mute_lbl),
                    )
                    .when_some(disc_opt, |el, disc_id| {
                        el.child(
                            div()
                                .id("stage-channel-discuss-btn")
                                .px(px(18.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .bg(rgb(self.palette.accent))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pending_stage_action =
                                        Some(StageAction::OpenLinkedDiscussionGroup(disc_id));
                                    cx.notify();
                                }))
                                .child(if is_zh { "进入讨论组" } else { "Discuss" }),
                        )
                    }),
            );
        }

        if let Some(dock_el) = render_tool_permission_dock_inline(
            &self.permission_dock,
            &self.palette,
            &self.lang_id,
            cx,
            |this, cx| {
                this.permission_dock.step_prev();
                cx.notify();
            },
            |this, cx| {
                this.permission_dock.step_next();
                cx.notify();
            },
            |this, approval_id, decision, cx| {
                this.permission_dock.decide(&approval_id, decision);
                this.pending_stage_action = Some(StageAction::DecideToolApproval {
                    approval_id,
                    decision,
                });
                cx.notify();
            },
        ) {
            root = root.child(dock_el);
        }

        if self.show_bot_start_bar {
            let pal = self.palette;
            let ob = pal.openbot_palette();
            let lang = self.lang_id.as_str();
            root = root.child(
                div()
                    .id("stage-bot-start-bar")
                    .w_full()
                    .h(px(52.0))
                    .flex_shrink_0()
                    .px(px(16.0))
                    .bg(if is_apple {
                        ob.bg_canvas()
                    } else {
                        rgb(pal.composer_bg).into()
                    })
                    .when(!is_apple, |el| {
                        el.border_t_1().border_color(rgb(pal.border_fg))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("stage-bot-start-btn")
                            .cursor_pointer()
                            .w_full()
                            .max_w(px(if is_apple { 320.0 } else { 9999.0 }))
                            .h(px(36.0))
                            .rounded(px(if is_apple { 18.0 } else { 8.0 }))
                            .bg(if is_apple {
                                ob.surface_light()
                            } else {
                                rgb(pal.accent).into()
                            })
                            .hover(move |s| s.opacity(0.88))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_apple {
                                ob.text_on_light()
                            } else {
                                rgb(0xFFFFFF).into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.pending_bot_start = true;
                                    cx.notify();
                                }),
                            )
                            .child(crate::i18n::tr_str(lang, "开始", "START")),
                    ),
            );
        }

        if let Some(menu) = self.active_context_menu.clone() {
            root = root.child(self.render_active_context_menu_overlay(menu, cx));
        }

        if self.more_menu_open && has_active_chat {
            root = root.child(render_stage_more_menu_overlay(
                is_group_chat,
                can_block_peer,
                self.is_muted_chat,
                self.is_pinned_chat,
                self.is_peer_blocked,
                self.message_ttl_seconds,
                self.ttl_submenu_open,
                &self.palette,
                &self.lang_id,
                cx,
                |this, action, cx| this.handle_topbar_action(action, cx),
            ));
        }

        if is_apple && self.pinned_popover_open && has_active_chat {
            root = root.child(render_openbot_pinned_messages_popover(
                &pinned_entries,
                &self.palette,
                &self.lang_id,
                cx,
                |this, action, cx| this.handle_topbar_action(action, cx),
            ));
        }

        if is_apple && self.model_picker_open && has_active_chat {
            let picker_props = OpenBotModelPickerPopoverProps {
                active_model: &self.active_model_label,
                active_effort: &self.active_thinking_effort,
                models: &self.available_models,
                active_provider_name: &self.active_provider_name,
                settings_default_model: &self.settings_default_model,
                bot_override_model: self.bot_override_model.as_deref(),
                catalog_synced: self.model_catalog_synced,
                needs_provider_selection: self.model_needs_provider_selection,
                can_override_bot_model: self.can_override_bot_model,
                show_thinking_effort: self.can_edit_thinking_effort
                    || self.active_fabushi_bot.is_some(),
            };
            root = root.child(render_openbot_model_picker_popover(
                &picker_props,
                &self.model_picker,
                &self.palette,
                &self.lang_id,
                cx,
                |this, action, cx| this.handle_topbar_action(action, cx),
            ));
        }

        if is_apple && self.context_popover_open && has_active_chat {
            if let Some(ref usage) = self.context_usage {
                root = root.child(crate::views::openbot::render_openbot_context_usage_popover(
                    usage,
                    self.context_breakdown_expanded,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| {
                        this.handle_topbar_action(TopBarUiAction::ContextPopoverAction(action), cx);
                    },
                ));
            }
        }

        if self.execution_popover_open && has_active_chat {
            if let Some(ref exec_info) = self.session_hud.execution_location {
                let has_inline_header = !self.external_header_hosted
                    && show_top_chrome
                    && !(self.select_mode_active || !self.selected_message_ids.is_empty());
                let top_y = if has_inline_header { 68.0 } else { 32.0 };
                root = root.child(render_execution_location_popover(
                    exec_info,
                    self.execution_popover_pinned,
                    top_y,
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, action, cx| {
                        this.handle_session_hud_action(action, cx);
                    },
                ));
            }
        }

        if is_apple
            && self.side_chats_popover_open
            && has_active_chat
            && !self.compact_floating_overlay
        {
            let is_bot = self.is_bot_chat || self.active_fabushi_bot.is_some();
            let is_thinking = !self.bot_activity_state.trim().is_empty()
                && !self.bot_activity_state.eq_ignore_ascii_case("idle");
            let has_inline_header = !self.external_header_hosted
                && show_top_chrome
                && !(self.select_mode_active || !self.selected_message_ids.is_empty());
            let has_session_hud = false;
            let top_y = if self.top_chrome_avatar_hosted
                && self.side_chats_trigger_bounds_probe.get().is_none()
            {
                compute_muse_top_chrome_popover_top_y(
                    is_bot,
                    is_group_chat,
                    is_thinking,
                    crate::views::stage::stage_bars::OPENBOT_HEADER_HEIGHT,
                )
            } else {
                resolve_muse_side_chats_popover_top_y(
                    self.stage_bounds_probe.get(),
                    self.transcript_bounds_probe.get(),
                    self.side_chats_trigger_bounds_probe.get(),
                    is_bot,
                    is_group_chat,
                    is_thinking,
                    has_inline_header,
                    has_session_hud,
                )
            };
            root = root.child(render_side_chats_popover(
                self.active_thread_id.as_deref(),
                self.draft_side_chat,
                &self.thread_tabs,
                self.side_chats_collapsed,
                &self.side_chats_search_query,
                self.side_chats_search_focused,
                self.side_chats_pinned_open,
                top_y,
                &self.palette,
                &self.lang_id,
                cx,
                |this, action, cx| this.handle_topbar_action(action, cx),
            ));
        }

        if let Some(ref trace) = self.active_trace_modal {
            let ob_palette = self.palette.openbot_palette();
            root = root.child(render_interactive_trace_waterfall_modal(
                trace,
                self.trace_modal_search_focused,
                &ob_palette,
                &self.lang_id,
                cx,
                |this, action, cx| this.handle_trace_modal_action(action, cx),
            ));
        }

        root
    }
}

pub(crate) fn stage_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns `Some((is_amber, label))` for the compact execution-surface clarity strip below the
/// Session HUD:
/// - Amber (`is_amber = true`) while a Local-First bot is waiting for startup local engine/provider
///   hydration (explicitly never masquerading as green `• 本机` nor silently falling back to cloud).
/// - Blue (`is_amber = false`) when the HUD is green `• 本机` yet the latest incoming bot bubble
///   came from the cloud server (e.g. triggered from mobile/web or earlier cloud turn) so a cloud
///   reply can never silently look like local execution.
pub fn detect_execution_surface_clarity_notice(
    exec_loc: Option<&ExecutionLocationHudState>,
    messages: &[MessageItemModel],
    lang_id: &str,
) -> Option<(bool, String)> {
    let loc = exec_loc?;
    let is_zh = lang_id.starts_with("zh");
    if !loc.is_local
        && !loc.locked_to_cloud
        && loc.mode == crate::app::preferences::BotExecutionMode::LocalFirst
        && (loc.reason == crate::views::app_shell::shell_bot_browser::LOCAL_BOOTSTRAP_PENDING_REASON_ZH
            || loc.reason.contains("本机引擎初始化中"))
    {
        return Some((
            true,
            if is_zh {
                "本机初始化中 · 新消息将在本机就绪后直接执行（不静默回退云端）".to_string()
            } else {
                "Local engine initializing · turns wait for local readiness (no silent cloud fallback)"
                    .to_string()
            },
        ));
    }
    if loc.is_local {
        let latest_incoming_is_cloud = messages
            .iter()
            .rev()
            .find(|m| !m.is_outgoing())
            .is_some_and(|m| match &m.content {
                MessageContent::Text { text, .. } => {
                    !text.contains("本地 AI 执行失败")
                        && (text.contains("· 云端)**")
                            || text.starts_with("🔧 **执行步骤 (")
                            || text.contains("⚠️ **执行失败 ("))
                }
                _ => false,
            });
        if latest_incoming_is_cloud {
            return Some((
                false,
                if is_zh {
                    "上一条回复来自云端服务器 · 当前已就绪，新消息将由本机直接执行".to_string()
                } else {
                    "Previous reply came from Cloud server · Local engine is ready for new turns"
                        .to_string()
                },
            ));
        }
    }
    None
}

#[cfg(test)]
mod row_height_fenwick_tests {
    use super::*;

    fn sample_msg(id: u64, lines: usize) -> MessageItemModel {
        let text = (0..lines)
            .map(|l| format!("line {l} for msg {id}"))
            .collect::<Vec<_>>()
            .join("\n");
        MessageItemModel {
            id,
            sender_id: (id % 3) + 1,
            sender_name: "User".to_string(),
            avatar_initials: "U".to_string(),
            avatar_color: 0x3B82F6,
            direction: MessageDirection::Incoming,
            timestamp: "12:00".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text,
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        }
    }

    /// Reference O(M) prefix-sum Vec cache preserved solely for equivalence and deterministic
    /// speedup proof benchmarking.
    struct LegacyVecRowHeightCache {
        measured_heights: std::collections::HashMap<u64, f32>,
        prefix_sums: Vec<f32>,
        total_height: f32,
    }

    impl LegacyVecRowHeightCache {
        fn new() -> Self {
            Self {
                measured_heights: std::collections::HashMap::new(),
                prefix_sums: Vec::new(),
                total_height: 0.0,
            }
        }

        fn rebuild(&mut self, messages: &[MessageItemModel]) {
            self.prefix_sums.clear();
            self.prefix_sums.reserve(messages.len());
            let mut accum = 0.0_f32;
            for (idx, msg) in messages.iter().enumerate() {
                let h = match self.measured_heights.get(&msg.id) {
                    Some(&measured) => measured,
                    None => {
                        let attached_prev = compute_attachment(messages, idx).0;
                        RowHeightCache::estimate_row_height(msg, attached_prev)
                    }
                };
                accum += h;
                self.prefix_sums.push(accum);
            }
            self.total_height = accum;
        }

        fn visible_range(
            &self,
            scroll_top: f32,
            viewport_height: f32,
            overscan_px: f32,
            total_items: usize,
        ) -> (usize, usize) {
            if total_items == 0 || self.prefix_sums.is_empty() {
                return (0, 0);
            }
            let top_bound = (scroll_top - overscan_px).max(0.0);
            let bottom_bound = scroll_top + viewport_height + overscan_px;
            let start_idx = match self.prefix_sums.binary_search_by(|&val| {
                val.partial_cmp(&top_bound)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) {
                Ok(ix) => ix,
                Err(ix) => ix.min(total_items.saturating_sub(1)),
            };
            let end_idx = match self.prefix_sums.binary_search_by(|&val| {
                val.partial_cmp(&bottom_bound)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) {
                Ok(ix) => ix,
                Err(ix) => ix.min(total_items.saturating_sub(1)),
            };
            (
                start_idx,
                end_idx.max(start_idx).min(total_items.saturating_sub(1)),
            )
        }
    }

    #[std::prelude::v1::test]
    fn fenwick_row_height_cache_matches_legacy_on_updates_pushes_and_queries() {
        let mut messages: Vec<MessageItemModel> = (1..=512)
            .map(|id| sample_msg(id, ((id % 5) + 1) as usize))
            .collect();

        let mut fenwick = RowHeightCache::new();
        fenwick.rebuild_prefix_sums(&messages);
        let mut legacy = LegacyVecRowHeightCache::new();
        legacy.rebuild(&messages);

        // Point updates across start, middle, and tail via update_measured_height (O(log M)).
        for step in 0..80usize {
            let idx = (step * 37) % messages.len();
            let msg_id = messages[idx].id;
            let measured = 44.0 + ((step * 19) % 240) as f32;
            assert!(fenwick.update_measured_height(msg_id, measured));
            assert!(
                !fenwick.is_dirty(),
                "indexed measured update must not mark cache dirty"
            );
            legacy.measured_heights.insert(msg_id, measured);
            legacy.rebuild(&messages);

            assert!(
                (fenwick.total_height - legacy.total_height).abs() < 1e-2,
                "total_height mismatch at step {step}"
            );
            for probe in [0usize, 1, idx, idx.saturating_sub(1), messages.len() - 1] {
                let f_sum = fenwick.prefix_sum(probe).expect("prefix_sum");
                let l_sum = legacy.prefix_sums[probe];
                assert!(
                    (f_sum - l_sum).abs() < 1e-2,
                    "prefix_sum mismatch at probe {probe}: fenwick={f_sum} vs legacy={l_sum}"
                );
            }
            for scroll_top in [0.0_f32, 350.0, fenwick.total_height * 0.5, fenwick.total_height] {
                assert_eq!(
                    fenwick.visible_range(scroll_top, 720.0, 280.0, messages.len()),
                    legacy.visible_range(scroll_top, 720.0, 280.0, messages.len()),
                    "visible_range mismatch at scroll_top={scroll_top}"
                );
            }
        }

        // Verify O(log M) push_row matches full rebuild.
        for extra_id in 513..=540u64 {
            let m = sample_msg(extra_id, 2);
            messages.push(m);
            let idx = messages.len() - 1;
            let attached = compute_attachment(&messages, idx).0;
            let h = RowHeightCache::estimate_row_height(&messages[idx], attached);
            fenwick.push_row(extra_id, h);
        }
        legacy.rebuild(&messages);
        assert_eq!(fenwick.len(), messages.len());
        for i in 0..messages.len() {
            let f_sum = fenwick.prefix_sum(i).expect("prefix_sum after push");
            let l_sum = legacy.prefix_sums[i];
            assert!(
                (f_sum - l_sum).abs() < 1e-2,
                "push_row prefix_sum mismatch at {i}: fenwick={f_sum} vs legacy={l_sum}"
            );
        }
    }

    #[std::prelude::v1::test]
    fn fenwick_row_height_cache_achieves_at_least_100x_speedup_over_full_rebuild() {
        const MSG_COUNT: usize = 16_384;
        const UPDATES: usize = 600;

        let messages: Vec<MessageItemModel> = (1..=MSG_COUNT as u64)
            .map(|id| sample_msg(id, ((id % 4) + 1) as usize))
            .collect();

        let update_plan: Vec<(usize, u64, f32, f32)> = (0..UPDATES)
            .map(|u| {
                let idx = (u * 257) % MSG_COUNT;
                let msg_id = messages[idx].id;
                let h = 48.0 + ((u * 31) % 300) as f32;
                let scroll_y = ((u * 997) % 600_000) as f32;
                (idx, msg_id, h, scroll_y)
            })
            .collect();

        let mut legacy = LegacyVecRowHeightCache::new();
        legacy.rebuild(&messages);
        let t0 = std::time::Instant::now();
        let mut legacy_checksum = 0usize;
        for &(_idx, msg_id, h, scroll_y) in &update_plan {
            legacy.measured_heights.insert(msg_id, h);
            legacy.rebuild(&messages);
            let (s, e) = legacy.visible_range(scroll_y, 800.0, 280.0, MSG_COUNT);
            legacy_checksum = legacy_checksum.wrapping_add(s).wrapping_add(e);
        }
        let legacy_ns = t0.elapsed().as_nanos().max(1);

        let mut fenwick = RowHeightCache::new();
        fenwick.rebuild_prefix_sums(&messages);
        let t1 = std::time::Instant::now();
        let mut fenwick_checksum = 0usize;
        for &(_idx, msg_id, h, scroll_y) in &update_plan {
            let _ = fenwick.update_measured_height(msg_id, h);
            let (s, e) = fenwick.visible_range(scroll_y, 800.0, 280.0, MSG_COUNT);
            fenwick_checksum = fenwick_checksum.wrapping_add(s).wrapping_add(e);
        }
        let fenwick_ns = t1.elapsed().as_nanos().max(1);

        assert_eq!(fenwick_checksum, legacy_checksum);
        assert!((fenwick.total_height - legacy.total_height).abs() < 1.0);

        let speedup = legacy_ns as f64 / fenwick_ns as f64;
        eprintln!(
            "[PerfProof][conversation_stage::RowHeightCache] M={MSG_COUNT} updates={UPDATES}: legacy={}us -> fenwick={}us ({speedup:.1}x faster)",
            legacy_ns / 1_000,
            fenwick_ns / 1_000
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup for Fenwick RowHeightCache, got {speedup:.1}x (legacy={}us vs fenwick={}us)",
            legacy_ns / 1_000,
            fenwick_ns / 1_000
        );
    }

    #[std::prelude::v1::test]
    fn execution_surface_clarity_notice_flags_bootstrap_and_cloud_origin_replies() {
        let bootstrapping = ExecutionLocationHudState {
            bot_user_id: 777_000,
            bot_display_name: "Fabushi".to_string(),
            is_local: false,
            mode: crate::app::preferences::BotExecutionMode::LocalFirst,
            locked_to_cloud: false,
            reason: crate::views::app_shell::shell_bot_browser::LOCAL_BOOTSTRAP_PENDING_REASON_ZH
                .to_string(),
            workspace_path: None,
            credential_summary: String::new(),
        };
        let (is_amber, text) =
            detect_execution_surface_clarity_notice(Some(&bootstrapping), &[], "zh-CN")
                .expect("bootstrap notice expected");
        assert!(is_amber);
        assert!(text.contains("本机初始化中"));

        let local_ready = ExecutionLocationHudState {
            is_local: true,
            reason: "本机进程内优先执行".to_string(),
            ..bootstrapping
        };
        let mut cloud_msg = sample_msg(10, 1);
        cloud_msg.direction = MessageDirection::Incoming;
        cloud_msg.content = MessageContent::Text {
            text: "🔧 **执行步骤 (29/29 · 云端)**\n\n⚠️ **执行失败 (PROVIDER_ERROR · 云端)**：429"
                .to_string(),
            is_edited: false,
        };
        let (is_amber2, text2) =
            detect_execution_surface_clarity_notice(Some(&local_ready), &[cloud_msg], "zh-CN")
                .expect("cloud reply notice expected under local HUD");
        assert!(!is_amber2);
        assert!(text2.contains("云端服务器"));

        let mut local_msg = sample_msg(11, 1);
        local_msg.direction = MessageDirection::Incoming;
        local_msg.content = MessageContent::Text {
            text: "已在本机微信向 Muse 打招呼。".to_string(),
            is_edited: false,
        };
        assert!(
            detect_execution_surface_clarity_notice(Some(&local_ready), &[local_msg], "zh-CN")
                .is_none()
        );
    }
}
