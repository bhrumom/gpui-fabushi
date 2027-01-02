//! 1:1 OpenBot Multi-Bot Group-Chat `WorkspaceChannelConversation`, `AwaitingReplies`,
//! `ChannelActivityIndicator`, `ChannelStoppedTasks` Loop Recovery, and Voice Attribution (`OB-F17`).
//! Mirrors `ChannelConversation.tsx`, `channel-conversation-rows.ts`, `ChannelActivityIndicator.tsx`,
//! `AwaitingReplies.tsx`, and `ChannelStoppedTasks.tsx`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fabushi_ui_specs::contracts::avatar::{AvatarMood, avatar_head_color};
use fabushi_ui_specs::contracts::channels::{
    CHANNEL_ASSIGNMENT_LIMIT_ERROR, Channel, ChannelIcon, ChannelMember, ChannelMessage,
    ChannelMessageAuthor, ChannelMessageAuthorKind, ChannelTask, ChannelTaskState, ChannelTaskWait,
};
use fabushi_ui_specs::contracts::conversation::ConversationMessageStatus;
use fabushi_ui_specs::contracts::mentions::without_own_name_label;
use gpui::prelude::FluentBuilder;
use gpui::*;
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{
    AgentAvatarProps, CHANNEL_ACTIVITY_OVERLAP_PX as BLOUB_ACTIVITY_OVERLAP_PX, CHANNEL_ROW_LIMIT,
    CHANNEL_ROW_OVERLAP_PX, ChannelActivityIndicatorState, ChannelAgentBrief, ChannelAvatarLayout,
    ChannelClusterEval, ChannelWorkerBrief, SidebarPlushRingKind, channel_activity_sentence,
    render_agent_avatar, render_channel_avatar, resolve_channel_cluster_sized,
};
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette, parse_css_color_to_rgba};
use crate::theme::{IconName, tg_icon_rgba};

/// Horizontal negative overlap between adjacent active/departing worker avatars (`-8.0px`).
pub const CHANNEL_ACTIVITY_OVERLAP_PX: f32 = BLOUB_ACTIVITY_OVERLAP_PX;
/// Automatic transfer/reassignment loop threshold (`8`).
pub const CHANNEL_ASSIGNMENT_LIMIT: u64 =
    fabushi_ui_specs::contracts::channels::CHANNEL_ASSIGNMENT_LIMIT;
/// Maximum concurrent active channel tasks before queuing with `ChannelFull` (`2`).
pub const CHANNEL_PARALLEL_LIMIT: usize =
    fabushi_ui_specs::contracts::channels::CHANNEL_PARALLEL_LIMIT;
/// Maximum bot-to-bot `channel_reply` replies per parent task (`2`).
pub const CHANNEL_REPLY_LIMIT: usize = fabushi_ui_specs::contracts::channels::CHANNEL_REPLY_LIMIT;
/// Maximum characters for a single bot-to-bot `channel_reply` message (`2_000`).
pub const CHANNEL_REPLY_CHARACTERS: usize =
    fabushi_ui_specs::contracts::channels::CHANNEL_REPLY_CHARACTERS;
/// Fallback display label shown when a channel message author has been deleted or is unavailable (`UI-F11`).
pub const UNAVAILABLE_CHANNEL_AUTHOR_LABEL: &str = "Unavailable agent";


/// Resolves a channel author display label, falling back to [`UNAVAILABLE_CHANNEL_AUTHOR_LABEL`]
/// when the agent is deleted or has an empty/whitespace name (`UI-F11`).
pub fn resolve_channel_author_label<'a>(author_name: Option<&'a str>) -> &'a str {
    author_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNAVAILABLE_CHANNEL_AUTHOR_LABEL)
}

/// Single coordinator routing event before consecutive-action merging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRoutingEvent {
    pub action: String,
    pub agent_id: String,
}

/// Merged compact `channel-routing` divider row (`channel-conversation-rows.ts:joinRoutingRows`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedRoutingRow {
    pub action: String,
    pub agent_ids: Vec<String>,
}


/// Formats a slice of display names into a natural English list (`"A"`, `"A and B"`, `"A, B, and C"`).
pub fn format_human_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

/// Exact 5 states tracked per awaited agent in `AwaitingReplies` (`AwaitingReplies.tsx:L10-L259`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AwaitingReplyState {
    Asked,
    Working,
    Replied,
    Failed,
    Stopped,
}

impl AwaitingReplyState {
    pub const ALL: [Self; 5] = [
        Self::Asked,
        Self::Working,
        Self::Replied,
        Self::Failed,
        Self::Stopped,
    ];

    pub const fn is_settled(self) -> bool {
        matches!(self, Self::Replied | Self::Failed | Self::Stopped)
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Asked | Self::Working)
    }

    pub const fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Stopped)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Asked => "Asked",
            Self::Working => "Working",
            Self::Replied => "Replied",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
        }
    }
}

/// Per-agent entry inside the collapsible `AwaitingReplies` progress bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitingReplyEntry {
    pub agent_id: String,
    pub agent_name: String,
    pub state: AwaitingReplyState,
    pub preview: Option<String>,
    pub delivery_id: Option<String>,
    pub waiting_reason: Option<String>,
}

impl AwaitingReplyEntry {
    pub fn can_answer(&self) -> bool {
        self.state.is_active()
            && self
                .waiting_reason
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty())
    }

    pub fn can_steer(&self) -> bool {
        self.state == AwaitingReplyState::Replied
            && self
                .delivery_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
    }

    pub fn can_stop(&self) -> bool {
        self.state.is_active()
    }
}

/// Interactive row and header actions emitted by `AwaitingRepliesTracker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AwaitingReplyAction {
    Answer {
        agent_id: String,
    },
    Steer {
        agent_id: String,
        delivery_id: String,
    },
    Stop {
        agent_id: String,
    },
    Dismiss,
}

/// Collapsible multi-bot `AwaitingReplies` tracker (automatically hidden when `archived == true` or empty).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitingRepliesTracker {
    pub entries: Vec<AwaitingReplyEntry>,
    pub collapsed: bool,
    pub dismissed: bool,
}

impl AwaitingRepliesTracker {
    pub fn new(entries: Vec<AwaitingReplyEntry>) -> Self {
        Self {
            entries,
            collapsed: false,
            dismissed: false,
        }
    }


    /// Returns `(done, total)` settled reply counts across all entries.
    pub fn progress(&self) -> (usize, usize) {
        let done = self.entries.iter().filter(|e| e.state.is_settled()).count();
        (done, self.entries.len())
    }


    pub fn failed_or_stopped_count(&self) -> usize {
        self.entries.iter().filter(|e| e.state.is_failure()).count()
    }

    pub fn all_settled(&self) -> bool {
        !self.entries.is_empty() && self.entries.iter().all(|e| e.state.is_settled())
    }

    /// Hidden whenever `archived == true`, explicitly dismissed, or empty.
    pub fn visible(&self, archived: bool) -> bool {
        !archived && !self.dismissed && !self.entries.is_empty()
    }


    pub fn toggle_collapsed(&mut self) {
        self.collapsed = !self.collapsed;
    }

    /// Dismisses the tracker bar once every awaited reply is settled (`Replied | Failed | Stopped`).
    pub fn dismiss(&mut self) -> bool {
        if self.all_settled() {
            self.dismissed = true;
            true
        } else {
            false
        }
    }


}


/// Canonical UI button labels for stopped channel task recovery.
pub const STOPPED_TASK_RECOVERY_ACTION_LABELS: [&str; 3] = ["Continue", "Reassign", "Cancel"];

/// Stopped or failed root channel task rendered above the composer (`ChannelStoppedTasks.tsx`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedChannelTaskBannerItem {
    pub task_id: String,
    pub owner_agent_id: Option<String>,
    pub error: Option<String>,
    pub run_agent_ids: Vec<String>,
    pub is_assignment_loop: bool,
}

impl StoppedChannelTaskBannerItem {
    pub fn from_channel_task(task: &ChannelTask, run_agent_ids: Vec<String>) -> Self {
        let is_assignment_loop = task.assignment_count >= CHANNEL_ASSIGNMENT_LIMIT
            || task.error.as_deref() == Some(CHANNEL_ASSIGNMENT_LIMIT_ERROR);
        Self {
            task_id: task.id.clone(),
            owner_agent_id: task.owner_agent_id.clone(),
            error: task.error.clone(),
            run_agent_ids,
            is_assignment_loop,
        }
    }


    /// Returns eligible reassign targets from `members`, strictly excluding `owner_agent_id`.
    pub fn reassign_candidates(&self, members: &[String]) -> Vec<String> {
        let excluded = self.owner_agent_id.as_deref().unwrap_or("");
        ChannelStoppedTasksState::reassign_candidates(members, excluded)
    }

}

/// Controller for frosted-glass `ChannelStoppedTasks` loop recovery cards above the composer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelStoppedTasksState {
    pub items: Vec<StoppedChannelTaskBannerItem>,
    pub open_reassign_dropdown_task_id: Option<String>,
    pub can_cancel: bool,
    #[serde(default)]
    pub resuming_ids: BTreeSet<String>,
    #[serde(default)]
    pub resume_dispatch_count: usize,
}

impl Default for ChannelStoppedTasksState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            open_reassign_dropdown_task_id: None,
            can_cancel: true,
            resuming_ids: BTreeSet::new(),
            resume_dispatch_count: 0,
        }
    }
}

impl ChannelStoppedTasksState {
    pub fn new(items: Vec<StoppedChannelTaskBannerItem>) -> Self {
        Self {
            items,
            open_reassign_dropdown_task_id: None,
            can_cancel: true,
            resuming_ids: BTreeSet::new(),
            resume_dispatch_count: 0,
        }
    }

    /// Idempotent double-click guard for resuming a stopped channel task (`UI-F14`).
    /// Returns `true` only on the first in-flight resume dispatch for an existing stopped task.
    pub fn begin_resume(&mut self, task_id: &str) -> bool {
        if !self.items.iter().any(|item| item.task_id == task_id) {
            return false;
        }
        if !self.resuming_ids.insert(task_id.to_string()) {
            return false;
        }
        self.resume_dispatch_count = self.resume_dispatch_count.saturating_add(1);
        true
    }

    /// Clears the in-flight resume guard for `task_id` once resumption settles or cancels.
    pub fn finish_resume(&mut self, task_id: &str) {
        self.resuming_ids.remove(task_id);
    }

    /// Returns `true` while a resume request for `task_id` is currently in flight.
    pub fn is_resuming(&self, task_id: &str) -> bool {
        self.resuming_ids.contains(task_id)
    }


    pub fn is_visible(&self, archived: bool) -> bool {
        !archived && !self.items.is_empty()
    }

    /// Returns eligible reassign targets from `members`, strictly excluding `owner_agent_id`.
    pub fn reassign_candidates(members: &[String], owner_agent_id: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for member in members {
            if member != owner_agent_id && seen.insert(member.as_str()) {
                candidates.push(member.clone());
            }
        }
        candidates
    }

    pub const fn action_labels() -> [&'static str; 3] {
        STOPPED_TASK_RECOVERY_ACTION_LABELS
    }



    pub fn remove_task(&mut self, task_id: &str) {
        self.items.retain(|item| item.task_id != task_id);
        self.resuming_ids.remove(task_id);
        if self.open_reassign_dropdown_task_id.as_deref() == Some(task_id) {
            self.open_reassign_dropdown_task_id = None;
        }
    }

}

/// Queue / parallel-limit wait notices rendered above the channel composer (`ChannelTaskWait`).

/// Interactive tucked-stack `AwaitingReplies` (`Subtasks`) section renderer for `.composer-stack` (`UI-F11` & `UI-F14`).
#[allow(clippy::too_many_arguments)]
pub fn render_tucked_awaiting_replies_section<V: 'static>(
    entries: &[AwaitingReplyEntry],
    collapsed: bool,
    palette: &crate::theme::TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_toggle_collapse: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_stop_agent: impl Fn(&mut V, String, &mut Context<V>) + Clone + 'static,
    on_inspect_wait: impl Fn(&mut V, String, &mut Context<V>) + Clone + 'static,
    on_dismiss_all: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Option<AnyElement> {
    if entries.is_empty() {
        return None;
    }
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let settled = entries.iter().filter(|e| e.state.is_settled()).count();
    let total = entries.len();
    let all_done = settled == total;
    let hover_bg = ob.hover();
    let dismiss_hover = ob.bg_control_active();
    let stop_hover = ob.bg_control_hover();

    let header = div()
        .id("composer-stack-subtasks-hdr")
        .h(px(30.0))
        .px(px(13.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_toggle_collapse(this, cx);
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                    if collapsed {
                        crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::ChevronRight
                    } else {
                        crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::ChevronDown
                    },
                    12.0,
                    ob.text_muted(),
                ))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            format!("子任务 ({settled}/{total})")
                        } else {
                            format!("Subtasks ({settled}/{total})")
                        }),
                ),
        )
        .when(all_done, |row| {
            row.child(
                div()
                    .id("composer-stack-subtasks-dismiss")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(move |s| s.bg(dismiss_hover))
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_dismiss_all(this, cx);
                        }),
                    )
                    .child(if is_zh { "清除" } else { "Dismiss" }),
            )
        });

    let mut box_el = div()
        .id("composer-stack-subtasks")
        .w_full()
        .flex()
        .flex_col()
        .child(header);

    if !collapsed {
        let mut rows_el = div()
            .id("composer-stack-subtasks-list")
            .max_h(px(203.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (idx, entry) in entries.iter().enumerate() {
            let aid = entry.agent_id.clone();
            let aid_inspect = entry.agent_id.clone();
            let stop_cb = on_stop_agent.clone();
            let inspect_cb = on_inspect_wait.clone();
            let is_active = entry.state.is_active();
            let can_answer = entry.can_answer();
            let status_txt = match entry.state {
                AwaitingReplyState::Working => {
                    if is_zh {
                        "思考中"
                    } else {
                        "Working"
                    }
                }
                AwaitingReplyState::Asked => {
                    if is_zh {
                        "待响应"
                    } else {
                        "Asked"
                    }
                }
                AwaitingReplyState::Replied => {
                    if is_zh {
                        "已回复"
                    } else {
                        "Replied"
                    }
                }
                AwaitingReplyState::Stopped => {
                    if is_zh {
                        "已停止"
                    } else {
                        "Stopped"
                    }
                }
                AwaitingReplyState::Failed => {
                    if is_zh {
                        "失败"
                    } else {
                        "Failed"
                    }
                }
            };
            let status_col = match entry.state {
                AwaitingReplyState::Replied => ob.success(),
                AwaitingReplyState::Asked => ob.warning(),
                AwaitingReplyState::Failed => ob.danger(),
                _ => ob.text_muted(),
            };
            let mood = match entry.state {
                AwaitingReplyState::Working => {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Working
                }
                AwaitingReplyState::Asked => {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Waiting
                }
                AwaitingReplyState::Failed => {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Failed
                }
                AwaitingReplyState::Replied => {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Responded
                }
                AwaitingReplyState::Stopped => {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Idle
                }
            };
            let clean_agent_name = crate::views::composer::collapse_single_line(&entry.agent_name);
            rows_el = rows_el.child(
                div()
                    .id(("composer-stack-subtask-row", idx))
                    .h(px(
                        crate::views::openbot::queue_and_voice::COMPOSER_STACK_ROW_HEIGHT_PX,
                    ))
                    .px(px(13.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(crate::components::avatar::render_plush_bot_avatar(
                        &clean_agent_name,
                        None,
                        None,
                        None,
                        16.0,
                        mood,
                        None,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(clean_agent_name),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(status_col)
                            .child(status_txt),
                    )
                    .when(is_active, |r| {
                        r.child(
                            div()
                                .id(("composer-stack-subtask-inspect", idx))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .cursor_pointer()
                                .hover(move |s| s.bg(stop_hover))
                                .text_size(px(11.0))
                                .text_color(if can_answer {
                                    ob.warning()
                                } else {
                                    ob.text_secondary()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        inspect_cb(this, aid_inspect.clone(), cx);
                                    }),
                                )
                                .child(if can_answer {
                                    if is_zh { "响应" } else { "Answer" }
                                } else if is_zh {
                                    "查看"
                                } else {
                                    "Inspect"
                                }),
                        )
                    })
                    .when(is_active, |r| {
                        r.child(
                            div()
                                .id(("composer-stack-subtask-stop", idx))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .cursor_pointer()
                                .hover(move |s| s.bg(stop_hover))
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        stop_cb(this, aid.clone(), cx);
                                    }),
                                )
                                .child(if is_zh { "停止" } else { "Stop" }),
                        )
                    }),
            );
        }
        box_el = box_el.child(rows_el);
    }

    Some(box_el.into_any_element())
}

/// Interactive tucked-stack `ChannelStoppedTasks` section renderer (`Continue` / `Resume all` / `Cancel`).
#[allow(clippy::too_many_arguments)]
pub fn render_tucked_stopped_tasks_section<V: 'static>(
    stopped: &ChannelStoppedTasksState,
    palette: &crate::theme::TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_continue_one: impl Fn(&mut V, String, &mut Context<V>) + Clone + 'static,
    on_resume_all: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_cancel_one: impl Fn(&mut V, String, &mut Context<V>) + Clone + 'static,
) -> Option<AnyElement> {
    let items = &stopped.items;
    if items.is_empty() {
        return None;
    }
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let mut box_el = div()
        .id("composer-stack-stopped-tasks")
        .w_full()
        .px(px(13.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.warning())
                        .child(if is_zh {
                            format!("已暂停任务 ({})", items.len())
                        } else {
                            format!("Stopped tasks ({})", items.len())
                        }),
                )
                .when(items.len() > 1, |row| {
                    row.child(
                        div()
                            .id("composer-stack-resume-all")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(ob.surface_light())
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    on_resume_all(this, cx);
                                }),
                            )
                            .child(if is_zh { "全部继续" } else { "Resume all" }),
                    )
                }),
        );

    let cancel_hover = ob.hover();
    for (idx, item) in items.iter().enumerate() {
        let tid_cont = item.task_id.clone();
        let tid_cancel = item.task_id.clone();
        let cb_cont = on_continue_one.clone();
        let cb_cancel = on_cancel_one.clone();
        let is_resuming = stopped.is_resuming(&item.task_id);
        let label = crate::views::composer::collapse_single_line(
            item.error.as_deref().unwrap_or(&item.task_id),
        );
        box_el = box_el.child(
            div()
                .id(("composer-stack-stopped-row", idx))
                .h(px(
                    crate::views::openbot::queue_and_voice::COMPOSER_STACK_ROW_HEIGHT_PX,
                ))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.0))
                        .text_color(ob.text_secondary())
                        .child(label),
                )
                .child(
                    div()
                        .id(("composer-stack-stopped-cont", idx))
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(ob.surface_light())
                        .when(is_resuming, |el| el.opacity(0.45))
                        .when(!is_resuming, |el| el.cursor_pointer())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_on_light())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !is_resuming {
                                    cb_cont(this, tid_cont.clone(), cx);
                                }
                            }),
                        )
                        .child(if is_resuming {
                            if is_zh { "继续中..." } else { "Resuming..." }
                        } else if is_zh {
                            "继续"
                        } else {
                            "Continue"
                        }),
                )
                .child(
                    div()
                        .id(("composer-stack-stopped-cancel", idx))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(cancel_hover))
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                cb_cancel(this, tid_cancel.clone(), cx);
                            }),
                        )
                        .child(if is_zh { "取消" } else { "Cancel" }),
                ),
        );
    }

    Some(box_el.into_any_element())
}
