//! Fabushi Agent TaskSpaces Co-Browsing Strip & Ownership-Preserving State Machine.
//!
//! Separates the user's personal browsing space (`我的空间`) from parallel Agent TaskSpaces
//! (`并行 Agent 任务空间`). Background agents never steal focus from the user's space, and
//! finishing an agent space respects `PageLedger`-style tab ownership (`User` vs `Agent`)
//! so user-opened tabs are never closed accidentally.

use std::collections::{BTreeMap, BTreeSet};

use bot_browser::BrowserControlMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::TdesktopThemePalette;
use crate::views::browser::openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, OpenBotBrowserIcon,
};
use crate::views::browser::workspace::BrowserWorkspace;

/// Canonical identifier for the user's personal browsing space (`我的空间`).
pub const USER_TASK_SPACE_ID: &str = "user_space";

/// Distinguishes the permanent user browsing space from parallel Agent TaskSpaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSpaceKind {
    User,
    Agent,
}

/// Live operational status for a TaskSpace card & status dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSpaceStatus {
    Browsing,
    Running,
    AwaitingTakeover,
    UserTakeover,
    Completed,
}

impl TaskSpaceStatus {
    /// Parses a wire status string from `BrowserAutomationEvent::TaskSpaceUpdated`.
    pub fn from_wire_status(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "browsing" | "idle" => Self::Browsing,
            "needs_takeover" | "awaiting_takeover" | "waiting_for_takeover" | "takeover" => {
                Self::AwaitingTakeover
            }
            "user_control" | "user_takeover" | "manual" => Self::UserTakeover,
            "finished" | "completed" | "done" => Self::Completed,
            _ => Self::Running,
        }
    }

    /// Derives a TaskSpace status from a `BrowserControlMode`.
    pub fn from_control_mode(mode: &BrowserControlMode) -> Self {
        match mode {
            BrowserControlMode::AiControlling { .. } => Self::Running,
            BrowserControlMode::WaitingForTakeover { .. } => Self::AwaitingTakeover,
            BrowserControlMode::UserTakeover { .. } => Self::UserTakeover,
            BrowserControlMode::Idle => Self::Completed,
        }
    }

    /// Localized concise status label for the Space strip.
    pub const fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Browsing, true) => "用户浏览",
            (Self::Browsing, false) => "Browsing",
            (Self::Running, true) => "运行中",
            (Self::Running, false) => "Running",
            (Self::AwaitingTakeover, true) => "待你接管",
            (Self::AwaitingTakeover, false) => "Needs You",
            (Self::UserTakeover, true) => "已接管",
            (Self::UserTakeover, false) => "In Control",
            (Self::Completed, true) => "已完成",
            (Self::Completed, false) => "Completed",
        }
    }

    /// Semantic RGB dot color matching the space's live state.
    pub const fn dot_rgb(self) -> u32 {
        match self {
            Self::Browsing => 0x3B82F6,
            Self::Running => 0x10B981,
            Self::AwaitingTakeover => 0xF59E0B,
            Self::UserTakeover => 0x6366F1,
            Self::Completed => 0x6B7280,
        }
    }
}

/// Per-tab ownership record mirroring `bot_browser::PageOrigin` (`Unknown`/User vs `Agent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskTabOrigin {
    User,
    Agent,
}

/// Choice presented when clicking 「结束空间」 on an Agent TaskSpace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishSpacePolicy {
    /// Keep the space's result page(s) in `我的空间` and close only intermediate agent tabs.
    KeepResultPages,
    /// Close every Agent-owned tab in the space while preserving all User-owned tabs.
    CloseAllAgentTabs,
}

/// Deterministic tab disposition computed when finishing an Agent TaskSpace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishSpacePlan {
    pub space_id: String,
    pub tabs_to_close: Vec<String>,
    pub tabs_retained_to_user: Vec<String>,
    pub next_active_space_id: String,
    pub next_active_tab_id: Option<String>,
}

/// Formats an arbitrary status/step string into a crisp 3–6 word action pill.
pub fn format_concise_action_pill(raw: &str, is_zh: bool) -> String {
    let cleaned = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return if is_zh {
            "正在处理页面…".to_string()
        } else {
            "Working on page…".to_string()
        };
    }

    let has_cjk = cleaned.chars().any(|c| {
        ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
    });
    if has_cjk {
        let chars: Vec<char> = cleaned.chars().collect();
        if chars.len() <= 16 {
            return cleaned;
        }
        let mut out: String = chars.into_iter().take(15).collect();
        out.push('…');
        return out;
    }

    let words: Vec<&str> = cleaned.split_whitespace().collect();
    let truncated = if words.len() > 6 {
        format!("{}…", words[..6].join(" "))
    } else {
        cleaned
    };
    let chars: Vec<char> = truncated.chars().collect();
    if chars.len() <= 34 {
        truncated
    } else {
        let trimmed: String = chars.into_iter().take(33).collect();
        let mut out = trimmed.trim_end().to_string();
        out.push('…');
        out
    }
}

/// Single Space entry in the Fabushi Co-Browsing Strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpaceEntry {
    pub id: String,
    pub name: String,
    pub kind: TaskSpaceKind,
    pub status: TaskSpaceStatus,
    pub action_pill: Option<String>,
    pub tab_ids: Vec<String>,
    pub tab_origins: BTreeMap<String, TaskTabOrigin>,
    pub active_tab_id: Option<String>,
    pub updated_at_ms: u64,
    pub profile_id: Option<String>,
    pub profile_label: Option<String>,
    pub profile_hue: Option<u16>,
}

impl TaskSpaceEntry {
    pub fn tab_count(&self) -> usize {
        self.tab_ids.len()
    }

    pub fn is_user_space(&self) -> bool {
        self.kind == TaskSpaceKind::User || self.id == USER_TASK_SPACE_ID
    }

    pub fn is_agent_controlled(&self) -> bool {
        self.kind == TaskSpaceKind::Agent && self.status == TaskSpaceStatus::Running
    }

    pub fn agent_tab_count(&self) -> usize {
        self.tab_ids
            .iter()
            .filter(|id| self.tab_origins.get(*id).copied() == Some(TaskTabOrigin::Agent))
            .count()
    }

    pub fn user_tab_count(&self) -> usize {
        self.tab_ids
            .iter()
            .filter(|id| self.tab_origins.get(*id).copied() != Some(TaskTabOrigin::Agent))
            .count()
    }
}

/// Pure-logic state machine for Fabushi Agent TaskSpaces Co-Browsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpacesState {
    pub spaces: Vec<TaskSpaceEntry>,
    pub active_space_id: String,
    pub finish_prompt_space_id: Option<String>,
    pub recently_finished_space_ids: BTreeSet<String>,
}

impl Default for TaskSpacesState {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TaskSpacesState {
    pub fn new(initial_user_tab_id: Option<String>) -> Self {
        let mut tab_ids = Vec::new();
        let mut tab_origins = BTreeMap::new();
        if let Some(ref tid) = initial_user_tab_id {
            if !tid.trim().is_empty() {
                tab_ids.push(tid.clone());
                tab_origins.insert(tid.clone(), TaskTabOrigin::User);
            }
        }
        let user_space = TaskSpaceEntry {
            id: USER_TASK_SPACE_ID.to_string(),
            name: "我的空间".to_string(),
            kind: TaskSpaceKind::User,
            status: TaskSpaceStatus::Browsing,
            action_pill: None,
            tab_ids,
            tab_origins,
            active_tab_id: initial_user_tab_id,
            updated_at_ms: 0,
            profile_id: None,
            profile_label: None,
            profile_hue: None,
        };
        Self {
            spaces: vec![user_space],
            active_space_id: USER_TASK_SPACE_ID.to_string(),
            finish_prompt_space_id: None,
            recently_finished_space_ids: BTreeSet::new(),
        }
    }

    fn ensure_user_space(&mut self) {
        if !self.spaces.iter().any(|s| s.id == USER_TASK_SPACE_ID) {
            self.spaces.insert(
                0,
                TaskSpaceEntry {
                    id: USER_TASK_SPACE_ID.to_string(),
                    name: "我的空间".to_string(),
                    kind: TaskSpaceKind::User,
                    status: TaskSpaceStatus::Browsing,
                    action_pill: None,
                    tab_ids: Vec::new(),
                    tab_origins: BTreeMap::new(),
                    active_tab_id: None,
                    updated_at_ms: 0,
                    profile_id: None,
                    profile_label: None,
                    profile_hue: None,
                },
            );
        }
    }

    /// Associates or clears a fingerprint profile badge on `space_id`.
    pub fn set_space_profile(
        &mut self,
        space_id: &str,
        profile_id: Option<String>,
        profile_label: Option<String>,
        profile_hue: Option<u16>,
    ) {
        if let Some(space) = self.spaces.iter_mut().find(|s| s.id == space_id) {
            space.profile_id = profile_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "default");
            if space.profile_id.is_some() {
                space.profile_label = profile_label
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                space.profile_hue = profile_hue.map(|h| h % 360);
            } else {
                space.profile_label = None;
                space.profile_hue = None;
            }
        }
    }

    pub fn active_space(&self) -> &TaskSpaceEntry {
        self.spaces
            .iter()
            .find(|s| s.id == self.active_space_id)
            .unwrap_or(&self.spaces[0])
    }

    pub fn is_user_space_active(&self) -> bool {
        self.active_space_id == USER_TASK_SPACE_ID
    }

    pub fn space_by_id(&self, space_id: &str) -> Option<&TaskSpaceEntry> {
        self.spaces.iter().find(|s| s.id == space_id)
    }

    pub fn space_by_id_mut(&mut self, space_id: &str) -> Option<&mut TaskSpaceEntry> {
        self.spaces.iter_mut().find(|s| s.id == space_id)
    }

    pub fn space_for_tab(&self, tab_id: &str) -> Option<&TaskSpaceEntry> {
        self.spaces
            .iter()
            .find(|s| s.tab_ids.iter().any(|id| id == tab_id))
    }

    pub fn agent_spaces(&self) -> impl Iterator<Item = &TaskSpaceEntry> {
        self.spaces.iter().filter(|s| s.kind == TaskSpaceKind::Agent)
    }

    pub fn running_agent_count(&self) -> usize {
        self.spaces
            .iter()
            .filter(|s| {
                s.kind == TaskSpaceKind::Agent
                    && matches!(
                        s.status,
                        TaskSpaceStatus::Running | TaskSpaceStatus::AwaitingTakeover
                    )
            })
            .count()
    }

    /// Returns the recorded `PageLedger`-compatible origin for `tab_id`.
    /// Unknown tabs default conservatively to `TaskTabOrigin::User` so they are never closed.
    pub fn tab_origin(&self, tab_id: &str) -> TaskTabOrigin {
        for space in &self.spaces {
            if let Some(&origin) = space.tab_origins.get(tab_id) {
                return origin;
            }
        }
        TaskTabOrigin::User
    }

    /// Focus-stealing protection invariant:
    /// - When the user is in `我的空间`, background agents MUST NEVER steal focus.
    /// - When the user is viewing another space, only updates for that active space may focus.
    pub fn should_allow_background_agent_focus(&self, session_id: &str) -> bool {
        if self.is_user_space_active() {
            return false;
        }
        self.space_by_id(&self.active_space_id).is_some_and(|s| {
            s.id == session_id || s.tab_ids.iter().any(|tid| tid == session_id)
        })
    }

    /// Registers a user-opened tab into `我的空间` with `TaskTabOrigin::User`.
    pub fn register_user_tab(&mut self, tab_id: &str, activate_user_space: bool) {
        let tid = tab_id.trim();
        if tid.is_empty() {
            return;
        }
        self.ensure_user_space();
        for space in &mut self.spaces {
            if space.id != USER_TASK_SPACE_ID {
                space.tab_ids.retain(|id| id != tid);
                if space.active_tab_id.as_deref() == Some(tid) {
                    space.active_tab_id = space.tab_ids.last().cloned();
                }
            }
        }
        if let Some(user_space) = self.space_by_id_mut(USER_TASK_SPACE_ID) {
            if !user_space.tab_ids.iter().any(|id| id == tid) {
                user_space.tab_ids.push(tid.to_string());
            }
            user_space
                .tab_origins
                .insert(tid.to_string(), TaskTabOrigin::User);
            user_space.active_tab_id = Some(tid.to_string());
        }
        if activate_user_space {
            self.active_space_id = USER_TASK_SPACE_ID.to_string();
            self.finish_prompt_space_id = None;
        }
    }

    /// Applies an authoritative `BrowserAutomationEvent::TaskSpaceUpdated` payload.
    /// Never steals `active_space_id` away from `我的空间` and never downgrades a `User` tab
    /// to `Agent` ownership.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_agent_space_event(
        &mut self,
        space_id: &str,
        name: &str,
        status: TaskSpaceStatus,
        active_session_id: Option<&str>,
        tab_session_ids: &[String],
        action_label: Option<&str>,
        is_zh: bool,
        now_ms: u64,
    ) {
        let sid = space_id.trim();
        if sid.is_empty() || sid == USER_TASK_SPACE_ID {
            return;
        }
        if status == TaskSpaceStatus::Completed {
            if self.recently_finished_space_ids.contains(sid) && self.space_by_id(sid).is_none() {
                return;
            }
        } else {
            self.recently_finished_space_ids.remove(sid);
        }
        self.ensure_user_space();

        let mut normalized_tabs: Vec<String> = Vec::new();
        for tid in tab_session_ids {
            let trimmed = tid.trim();
            if !trimmed.is_empty() && !normalized_tabs.iter().any(|x| x == trimmed) {
                normalized_tabs.push(trimmed.to_string());
            }
        }
        if let Some(active_sid) = active_session_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !normalized_tabs.iter().any(|x| x == active_sid) {
                normalized_tabs.push(active_sid.to_string());
            }
        }

        let existing_user_tabs: Vec<String> = normalized_tabs
            .iter()
            .filter(|tid| {
                self.tab_origin(tid) == TaskTabOrigin::User && self.space_for_tab(tid).is_some()
            })
            .cloned()
            .collect();

        // Remove newly claimed agent tabs from other agent spaces so each tab has one owner space.
        // Never yank an explicitly user-owned tab out of `我的空间`.
        for space in &mut self.spaces {
            if space.id == sid || space.id == USER_TASK_SPACE_ID {
                continue;
            }
            space
                .tab_ids
                .retain(|tid| !normalized_tabs.iter().any(|nt| nt == tid));
            if let Some(ref cur) = space.active_tab_id {
                if !space.tab_ids.iter().any(|t| t == cur) {
                    space.active_tab_id = space.tab_ids.last().cloned();
                }
            }
        }

        let display_name = if name.trim().is_empty() {
            if is_zh {
                "Fabushi 任务空间".to_string()
            } else {
                "Fabushi TaskSpace".to_string()
            }
        } else {
            name.trim().to_string()
        };
        let formatted_pill = action_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format_concise_action_pill(s, is_zh));

        if let Some(space) = self.space_by_id_mut(sid) {
            space.name = display_name;
            space.status = status;
            if let Some(pill) = formatted_pill {
                space.action_pill = Some(pill);
            } else if status == TaskSpaceStatus::Completed {
                space.action_pill = None;
            }
            for tid in &normalized_tabs {
                if !space.tab_ids.iter().any(|x| x == tid) {
                    space.tab_ids.push(tid.clone());
                }
                let origin = if existing_user_tabs.iter().any(|u| u == tid) {
                    TaskTabOrigin::User
                } else {
                    *space.tab_origins.get(tid).unwrap_or(&TaskTabOrigin::Agent)
                };
                space.tab_origins.insert(tid.clone(), origin);
            }
            if let Some(active_sid) = active_session_id.map(str::trim).filter(|s| !s.is_empty()) {
                space.active_tab_id = Some(active_sid.to_string());
            } else if space.active_tab_id.is_none() {
                space.active_tab_id = space.tab_ids.last().cloned();
            }
            space.updated_at_ms = now_ms;
        } else {
            let mut origins = BTreeMap::new();
            for tid in &normalized_tabs {
                let origin = if existing_user_tabs.iter().any(|u| u == tid) {
                    TaskTabOrigin::User
                } else {
                    TaskTabOrigin::Agent
                };
                origins.insert(tid.clone(), origin);
            }
            let active_tab_id = active_session_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| normalized_tabs.last().cloned());
            self.spaces.push(TaskSpaceEntry {
                id: sid.to_string(),
                name: display_name,
                kind: TaskSpaceKind::Agent,
                status,
                action_pill: formatted_pill,
                tab_ids: normalized_tabs,
                tab_origins: origins,
                active_tab_id,
                updated_at_ms: now_ms,
                profile_id: None,
                profile_label: None,
                profile_hue: None,
            });
        }
    }

    /// Surfaces an active bot browser session into its existing Agent TaskSpace (or creates a
    /// dedicated space keyed by `session_id`) without stealing focus from `我的空间`.
    pub fn sync_agent_session_tab(
        &mut self,
        session_id: &str,
        fallback_name: &str,
        control_mode: &BrowserControlMode,
        action_label: Option<&str>,
        is_zh: bool,
        now_ms: u64,
    ) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let target_space_id = self
            .spaces
            .iter()
            .find(|s| {
                s.kind == TaskSpaceKind::Agent
                    && (s.id == sid || s.tab_ids.iter().any(|tid| tid == sid))
            })
            .map(|s| s.id.clone())
            .unwrap_or_else(|| sid.to_string());
        let status = TaskSpaceStatus::from_control_mode(control_mode);
        let existing_name = self
            .space_by_id(&target_space_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| {
                let trimmed = fallback_name.trim();
                if trimmed.is_empty() {
                    if is_zh {
                        "Fabushi 代理任务".to_string()
                    } else {
                        "Fabushi Agent Task".to_string()
                    }
                } else {
                    trimmed.to_string()
                }
            });
        let existing_tabs = self
            .space_by_id(&target_space_id)
            .map(|s| s.tab_ids.clone())
            .unwrap_or_default();
        let mut merged_tabs = existing_tabs;
        if !merged_tabs.iter().any(|t| t == sid) {
            merged_tabs.push(sid.to_string());
        }
        self.upsert_agent_space_event(
            &target_space_id,
            &existing_name,
            status,
            Some(sid),
            &merged_tabs,
            action_label,
            is_zh,
            now_ms,
        );
    }

    /// Updates the live 3–6 word action pill on the Agent TaskSpace containing `session_id`.
    pub fn update_action_pill_for_session(
        &mut self,
        session_id: &str,
        label: &str,
        is_zh: bool,
        now_ms: u64,
    ) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let pill = format_concise_action_pill(label, is_zh);
        if let Some(space) = self.spaces.iter_mut().find(|s| {
            s.kind == TaskSpaceKind::Agent && (s.id == sid || s.tab_ids.iter().any(|t| t == sid))
        }) {
            space.action_pill = Some(pill);
            if space.status == TaskSpaceStatus::Completed {
                space.status = TaskSpaceStatus::Running;
            }
            space.updated_at_ms = now_ms;
        }
    }

    /// Switches the active Space and returns the preferred `tab_id` inside that Space.
    pub fn select_space(&mut self, space_id: &str) -> Option<String> {
        let exists = self.spaces.iter().any(|s| s.id == space_id);
        if !exists {
            return None;
        }
        self.active_space_id = space_id.to_string();
        if self.finish_prompt_space_id.as_deref() != Some(space_id) {
            self.finish_prompt_space_id = None;
        }
        self.space_by_id(space_id)
            .and_then(|s| s.active_tab_id.clone().or_else(|| s.tab_ids.last().cloned()))
    }

    /// Synchronizes `active_space_id` when the user directly activates `tab_id`.
    pub fn select_tab(&mut self, tab_id: &str) {
        if let Some(space) = self
            .spaces
            .iter_mut()
            .find(|s| s.tab_ids.iter().any(|id| id == tab_id))
        {
            space.active_tab_id = Some(tab_id.to_string());
            self.active_space_id = space.id.clone();
        }
    }

    /// Transitions an Agent TaskSpace into manual user takeover mode and selects it.
    pub fn take_over_space(&mut self, space_id: &str, is_zh: bool) -> Option<String> {
        let tab_id = {
            let space = self.space_by_id_mut(space_id)?;
            if space.is_user_space() {
                return space.active_tab_id.clone().or_else(|| space.tab_ids.last().cloned());
            }
            space.status = TaskSpaceStatus::UserTakeover;
            space.action_pill = Some(if is_zh {
                "由你接管操作中".to_string()
            } else {
                "You're in control".to_string()
            });
            space.active_tab_id.clone().or_else(|| space.tab_ids.last().cloned())
        };
        self.active_space_id = space_id.to_string();
        self.finish_prompt_space_id = None;
        tab_id
    }

    /// Hands an Agent TaskSpace back to the Agent and clears waiting/takeover states.
    pub fn hand_back_space(&mut self, space_id: &str, is_zh: bool) -> Option<String> {
        let tab_id = {
            let space = self.space_by_id_mut(space_id)?;
            if space.is_user_space() {
                return None;
            }
            space.status = TaskSpaceStatus::Running;
            space.action_pill = Some(if is_zh {
                "正在继续执行…".to_string()
            } else {
                "Resuming agent task…".to_string()
            });
            space.active_tab_id.clone().or_else(|| space.tab_ids.last().cloned())
        };
        self.finish_prompt_space_id = None;
        tab_id
    }

    /// Opens the inline 「结束空间」 policy choice (`保留结果页` vs `关闭全部 Agent 标签`).
    pub fn request_finish_space(&mut self, space_id: &str) -> bool {
        if space_id == USER_TASK_SPACE_ID {
            return false;
        }
        if self.space_by_id(space_id).is_none() {
            return false;
        }
        if self.finish_prompt_space_id.as_deref() == Some(space_id) {
            self.finish_prompt_space_id = None;
        } else {
            self.finish_prompt_space_id = Some(space_id.to_string());
        }
        true
    }

    pub fn cancel_finish_space(&mut self) {
        self.finish_prompt_space_id = None;
    }

    /// Finishes an Agent TaskSpace using `policy`, strictly honoring `PageLedger` ownership:
    /// - User-owned tabs (`TaskTabOrigin::User`) are NEVER returned in `tabs_to_close`; they are
    ///   migrated safely back into `我的空间`.
    /// - Under `KeepResultPages`, the space's active (or latest) result tab is also retained and
    ///   promoted into `我的空间` as `TaskTabOrigin::User`, while only intermediate agent tabs close.
    pub fn finish_space(
        &mut self,
        space_id: &str,
        policy: FinishSpacePolicy,
    ) -> Option<FinishSpacePlan> {
        if space_id == USER_TASK_SPACE_ID {
            return None;
        }
        let idx = self.spaces.iter().position(|s| s.id == space_id)?;
        let removed = self.spaces.remove(idx);
        self.ensure_user_space();
        if self.finish_prompt_space_id.as_deref() == Some(space_id) {
            self.finish_prompt_space_id = None;
        }

        let result_tab_id = removed
            .active_tab_id
            .clone()
            .filter(|id| removed.tab_ids.iter().any(|t| t == id))
            .or_else(|| removed.tab_ids.last().cloned());

        let mut tabs_to_close = Vec::new();
        let mut tabs_retained_to_user = Vec::new();

        for tid in &removed.tab_ids {
            let origin = removed
                .tab_origins
                .get(tid)
                .copied()
                .unwrap_or(TaskTabOrigin::User);
            match origin {
                TaskTabOrigin::User => {
                    // Red line: NEVER close a user-owned tab when finishing an agent space.
                    tabs_retained_to_user.push(tid.clone());
                }
                TaskTabOrigin::Agent => match policy {
                    FinishSpacePolicy::KeepResultPages
                        if result_tab_id.as_deref() == Some(tid.as_str()) =>
                    {
                        tabs_retained_to_user.push(tid.clone());
                    }
                    FinishSpacePolicy::KeepResultPages | FinishSpacePolicy::CloseAllAgentTabs => {
                        tabs_to_close.push(tid.clone());
                    }
                },
            }
        }

        if let Some(user_space) = self.space_by_id_mut(USER_TASK_SPACE_ID) {
            for tid in &tabs_retained_to_user {
                if !user_space.tab_ids.iter().any(|x| x == tid) {
                    user_space.tab_ids.push(tid.clone());
                }
                user_space
                    .tab_origins
                    .insert(tid.clone(), TaskTabOrigin::User);
            }
            if let Some(last_retained) = tabs_retained_to_user.last() {
                user_space.active_tab_id = Some(last_retained.clone());
            }
        }

        let next_active_space_id = if self.active_space_id == space_id {
            self.active_space_id = USER_TASK_SPACE_ID.to_string();
            USER_TASK_SPACE_ID.to_string()
        } else {
            self.active_space_id.clone()
        };
        let next_active_tab_id = self
            .space_by_id(&next_active_space_id)
            .and_then(|s| s.active_tab_id.clone().or_else(|| s.tab_ids.last().cloned()));
        self.recently_finished_space_ids.insert(space_id.to_string());

        Some(FinishSpacePlan {
            space_id: space_id.to_string(),
            tabs_to_close,
            tabs_retained_to_user,
            next_active_space_id,
            next_active_tab_id,
        })
    }

    /// Returns the open tab IDs (preserving `open_tab_ids` order) belonging to `space_id`:
    /// - For an Agent TaskSpace: returns ONLY tabs explicitly assigned to that space.
    /// - For `我的空间` (`USER_TASK_SPACE_ID`): returns tabs assigned to `我的空间` plus any
    ///   open tab not claimed by an Agent TaskSpace (so newly opened user tabs never vanish).
    pub fn visible_tab_ids_for_space(&self, space_id: &str, open_tab_ids: &[String]) -> Vec<String> {
        let Some(target) = self.space_by_id(space_id) else {
            return open_tab_ids.to_vec();
        };
        if target.is_user_space() {
            open_tab_ids
                .iter()
                .filter(|tid| {
                    target.tab_ids.iter().any(|x| x == *tid)
                        || !self
                            .spaces
                            .iter()
                            .filter(|s| s.kind == TaskSpaceKind::Agent)
                            .any(|s| s.tab_ids.iter().any(|x| x == *tid))
                })
                .cloned()
                .collect()
        } else {
            open_tab_ids
                .iter()
                .filter(|tid| target.tab_ids.iter().any(|x| x == *tid))
                .cloned()
                .collect()
        }
    }

    /// Returns the open tab IDs belonging to the currently active TaskSpace.
    pub fn visible_tab_ids_for_active_space(&self, open_tab_ids: &[String]) -> Vec<String> {
        self.visible_tab_ids_for_space(&self.active_space_id, open_tab_ids)
    }

    /// Reconciles space membership against the live open tab IDs in `OpenBotBrowserSession`.
    pub fn sync_with_open_tabs(&mut self, open_tab_ids: &[String], active_tab_id: Option<&str>) {
        self.ensure_user_space();
        for space in &mut self.spaces {
            space
                .tab_ids
                .retain(|id| open_tab_ids.iter().any(|open| open == id));
            space
                .tab_origins
                .retain(|id, _| open_tab_ids.iter().any(|open| open == id));
            if let Some(ref cur) = space.active_tab_id {
                if !space.tab_ids.iter().any(|id| id == cur) {
                    space.active_tab_id = space.tab_ids.last().cloned();
                }
            }
        }

        for open_id in open_tab_ids {
            let assigned = self
                .spaces
                .iter()
                .any(|s| s.tab_ids.iter().any(|id| id == open_id));
            if !assigned {
                if let Some(user_space) = self.space_by_id_mut(USER_TASK_SPACE_ID) {
                    user_space.tab_ids.push(open_id.clone());
                    user_space
                        .tab_origins
                        .insert(open_id.clone(), TaskTabOrigin::User);
                    if user_space.active_tab_id.is_none() {
                        user_space.active_tab_id = Some(open_id.clone());
                    }
                }
            }
        }

        if let Some(active_tid) = active_tab_id {
            if let Some(space) = self
                .spaces
                .iter_mut()
                .find(|s| s.tab_ids.iter().any(|id| id == active_tid))
            {
                space.active_tab_id = Some(active_tid.to_string());
            }
        }
    }
}

// ============================================================================
// BrowserWorkspace TaskSpaces Actions & Apple/Arc-Clean Co-Browsing Strip UI
// ============================================================================

impl BrowserWorkspace {
    /// Synchronizes CEF `set_agent_driven` across every live CEF tab mapped to `tab_ids`
    /// (plus any CEF surface target owned by registered sessions in `session_registry`).
    pub fn sync_cef_agent_driven_for_tabs(&self, tab_ids: &[String], agent_driven: bool) {
        let mut seen_cef_ids = BTreeSet::new();
        for tid in tab_ids {
            if let Some(&cef_tid) = self.tab_cef_ids.get(tid) {
                let host = self.cef_host_for_tab(tid);
                let key = (std::sync::Arc::as_ptr(&host) as usize, cef_tid);
                if seen_cef_ids.insert(key) {
                    host.set_agent_driven(cef_tid, agent_driven);
                }
            }
            if let Some(sess) = self.session_registry.get_session(tid) {
                if let Some((host, cef_tid)) = sess.backend().cef_surface_target() {
                    let key = (std::sync::Arc::as_ptr(&host) as usize, cef_tid);
                    if seen_cef_ids.insert(key) {
                        host.set_agent_driven(cef_tid, agent_driven);
                    }
                }
            }
        }
    }

    fn collect_space_tab_ids(&self, space_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .task_spaces
            .space_by_id(space_id)
            .map(|s| s.tab_ids.clone())
            .unwrap_or_default();
        for reg_tid in self.session_registry.tab_ids_for_task_space(space_id) {
            if !ids.iter().any(|x| x == &reg_tid) {
                ids.push(reg_tid);
            }
        }
        ids
    }

    pub fn select_task_space(&mut self, space_id: &str, cx: &mut Context<Self>) {
        let target_tab = self.task_spaces.select_space(space_id);
        if let Some(tab_id) = target_tab {
            if self.session.tab_by_id(&tab_id).is_some() {
                let _ = self.activate_tab(&tab_id, cx);
                return;
            }
        }
        cx.notify();
    }

    /// User clicks 「接管」 (Take Over) on an Agent TaskSpace:
    /// 1. Transitions UI space into `UserTakeover` and activates its tab.
    /// 2. Persists `begin_user_control` in `PageLedgerStore` via `session_registry.hand_off_task_space`.
    /// 3. Toggles CEF `set_agent_driven(cef_tid, false)` on every tab in the space so native file
    ///    choosers, passkeys, and human input work unimpeded.
    pub fn take_over_task_space(&mut self, space_id: &str, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let mut space_tabs = self.collect_space_tab_ids(space_id);
        let target_tab = self.task_spaces.take_over_space(space_id, is_zh);
        if let Some(ref tab_id) = target_tab {
            if !space_tabs.iter().any(|x| x == tab_id) {
                space_tabs.push(tab_id.clone());
            }
            if self.session.active_tab_id.as_deref() != Some(tab_id.as_str())
                && self.session.tab_by_id(tab_id).is_some()
            {
                let _ = self.activate_tab(tab_id, cx);
            }
            self.agent_overlay.hide_cursor(tab_id);
        }
        if !space_tabs.iter().any(|x| x == &self.active_session_id) {
            space_tabs.push(self.active_session_id.clone());
        }
        self.agent_overlay.hide_cursor(&self.active_session_id);
        let _ = self
            .session_registry
            .hand_off_task_space(space_id, Some("user_takeover"));
        self.sync_cef_agent_driven_for_tabs(&space_tabs, false);
        self.user_take_over(cx);
    }

    /// User clicks 「交回 Agent」 (Hand Back) on an Agent TaskSpace:
    /// 1. Transitions UI space back to `Running`.
    /// 2. Persists `cancel_user_control` in `PageLedgerStore` via `session_registry.take_over_task_space`.
    /// 3. Restores CEF `set_agent_driven(cef_tid, true)` on every agent-owned tab in the space.
    pub fn hand_back_task_space(&mut self, space_id: &str, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let mut space_tabs = self.collect_space_tab_ids(space_id);
        let target_tab = self.task_spaces.hand_back_space(space_id, is_zh);
        if let Some(ref tab_id) = target_tab {
            if !space_tabs.iter().any(|x| x == tab_id) {
                space_tabs.push(tab_id.clone());
            }
            if self.session.active_tab_id.as_deref() != Some(tab_id.as_str())
                && self.session.tab_by_id(tab_id).is_some()
            {
                let _ = self.activate_tab(tab_id, cx);
            }
        }
        if !space_tabs.iter().any(|x| x == &self.active_session_id) {
            space_tabs.push(self.active_session_id.clone());
        }
        for tid in &space_tabs {
            self.takeover_reasons_by_tab.remove(tid);
        }
        self.active_takeover_reason = None;
        let _ = self.session_registry.take_over_task_space(space_id);
        self.sync_cef_agent_driven_for_tabs(&space_tabs, true);
        self.user_resume_ai_from_dock(cx);
    }

    /// User finishes an Agent TaskSpace with `policy`:
    /// 1. Persists the ownership-safe finish plan in `PageLedgerStore` via
    ///    `session_registry.plan_and_persist_task_space_finish`.
    /// 2. Promotes retained/user tabs into `我的空间` and toggles CEF `set_agent_driven(cef_tid, false)`.
    /// 3. Closes ONLY agent-owned tabs marked for closing while guaranteeing user-owned tabs stay open.
    pub fn finish_task_space(
        &mut self,
        space_id: &str,
        policy: FinishSpacePolicy,
        cx: &mut Context<Self>,
    ) {
        let keep_policy = match policy {
            FinishSpacePolicy::KeepResultPages => "results",
            FinishSpacePolicy::CloseAllAgentTabs => "none",
        };
        let registry_summary = self
            .session_registry
            .plan_and_persist_task_space_finish(space_id, keep_policy, &[])
            .ok();
        let Some(mut plan) = self.task_spaces.finish_space(space_id, policy) else {
            return;
        };
        if let Some(ref summary) = registry_summary {
            for retained in summary
                .plan
                .retain_targets
                .iter()
                .chain(summary.plan.preserved_user_targets.iter())
            {
                if !plan.tabs_retained_to_user.iter().any(|x| x == retained) {
                    plan.tabs_retained_to_user.push(retained.clone());
                }
            }
            for close_tid in &summary.plan.close_targets {
                if !plan.tabs_retained_to_user.iter().any(|x| x == close_tid)
                    && !plan.tabs_to_close.iter().any(|x| x == close_tid)
                {
                    plan.tabs_to_close.push(close_tid.clone());
                }
            }
            plan.tabs_to_close
                .retain(|tid| !plan.tabs_retained_to_user.iter().any(|r| r == tid));
        }

        // Retained / promoted tabs belong to the human user in `我的空间` now.
        if !plan.tabs_retained_to_user.is_empty() {
            self.sync_cef_agent_driven_for_tabs(&plan.tabs_retained_to_user, false);
        }
        for tid in &plan.tabs_to_close {
            self.agent_overlay.hide_cursor(tid);
        }
        if !plan.tabs_to_close.is_empty() {
            let _ = self.close_tabs(&plan.tabs_to_close, cx);
        }
        if let Some(next_tab) = plan.next_active_tab_id {
            if self.session.tab_by_id(&next_tab).is_some()
                && self.session.active_tab_id.as_deref() != Some(next_tab.as_str())
            {
                let _ = self.activate_tab(&next_tab, cx);
                return;
            }
        }
        let is_zh = self.language_id.starts_with("zh");
        self.status_banner = Some(match policy {
            FinishSpacePolicy::KeepResultPages => {
                if is_zh {
                    format!(
                        "已结束任务空间，已将 {} 个结果页保留至「我的空间」",
                        plan.tabs_retained_to_user.len()
                    )
                } else {
                    format!(
                        "Finished TaskSpace; kept {} result page(s) in My Space",
                        plan.tabs_retained_to_user.len()
                    )
                }
            }
            FinishSpacePolicy::CloseAllAgentTabs => {
                if is_zh {
                    format!(
                        "已结束任务空间，关闭 {} 个 Agent 标签（用户标签均已保留）",
                        plan.tabs_to_close.len()
                    )
                } else {
                    format!(
                        "Finished TaskSpace; closed {} agent tab(s) (user tabs preserved)",
                        plan.tabs_to_close.len()
                    )
                }
            }
        });
        cx.notify();
    }

    /// Renders the Apple/Arc-clean Fabushi Agent TaskSpaces Co-Browsing Strip separating
    /// `我的空间（用户浏览）` from parallel Agent TaskSpaces.
    pub(crate) fn render_fabushi_task_spaces_strip(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user_space = self
            .task_spaces
            .space_by_id(USER_TASK_SPACE_ID)
            .cloned()
            .unwrap_or_else(|| TaskSpacesState::default().spaces[0].clone());
        let user_active = self.task_spaces.is_user_space_active();
        let running_agents = self.task_spaces.running_agent_count();
        let agent_spaces: Vec<TaskSpaceEntry> = self.task_spaces.agent_spaces().cloned().collect();
        let finish_prompt_space = self
            .task_spaces
            .finish_prompt_space_id
            .as_deref()
            .and_then(|id| self.task_spaces.space_by_id(id))
            .cloned();

        let user_pill = div()
            .id("fabushi-space-pill-user")
            .h(px(26.0))
            .px(px(9.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(if user_active {
                ob.accent_soft()
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(if user_active {
                TdesktopThemePalette::rgba_with_alpha(0x3B82F6, 0.52)
            } else {
                ob.border_hairline()
            })
            .hover(|s| s.bg(if user_active { ob.accent_soft() } else { ob.hover() }))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.select_task_space(USER_TASK_SPACE_ID, cx);
                    cx.stop_propagation();
                }),
            )
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::UserRound,
                12.0,
                if user_active {
                    ob.accent_text()
                } else {
                    ob.text_secondary()
                },
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(if user_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if user_active {
                        ob.accent_text()
                    } else {
                        ob.text_primary()
                    })
                    .child(if is_zh { "我的空间" } else { "My Space" }),
            )
            .child(
                div()
                    .px(px(5.0))
                    .py(px(0.5))
                    .rounded_full()
                    .bg(ob.bg_surface_raised())
                    .text_size(px(10.0))
                    .text_color(ob.text_muted())
                    .child(user_space.tab_count().to_string()),
            )
            .when_some(
                user_space.profile_id.as_deref().filter(|id| *id != "default"),
                |pill, pid| {
                    let hue_col = user_space
                        .profile_hue
                        .map(|h| browser_profile_hue_color(h, ob))
                        .unwrap_or_else(|| ob.accent());
                    let label = user_space
                        .profile_label
                        .clone()
                        .unwrap_or_else(|| pid.to_string());
                    pill.child(
                        div()
                            .px(px(5.5))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(ob.bg_surface_raised())
                            .border_1()
                            .border_color(Rgba {
                                r: hue_col.r,
                                g: hue_col.g,
                                b: hue_col.b,
                                a: 0.42,
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(div().w(px(5.5)).h(px(5.5)).rounded_full().bg(hue_col))
                            .child(
                                div()
                                    .max_w(px(72.0))
                                    .truncate()
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(label),
                            ),
                    )
                },
            )
            .when(user_active && running_agents > 0, |pill| {
                pill.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(ob.text_muted())
                        .child(if is_zh { "· 焦点受保护" } else { "· Protected" }),
                )
            });

        let mut agent_row = div()
            .id("fabushi-agent-spaces-scroll")
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .overflow_x_scroll();

        if agent_spaces.is_empty() {
            agent_row = agent_row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(6.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Sparkles,
                        11.5,
                        ob.text_muted(),
                    ))
                    .child(if is_zh {
                        "Fabushi 并行 Agent 任务空间就绪（Agent 浏览不会打断我的空间）"
                    } else {
                        "Fabushi parallel Agent TaskSpaces ready (never interrupts My Space)"
                    }),
            );
        } else {
            for (idx, space) in agent_spaces.iter().enumerate() {
                let is_active = self.task_spaces.active_space_id == space.id;
                let dot_hex = space.status.dot_rgb();
                let space_id_select = space.id.clone();
                let space_id_takeover = space.id.clone();
                let space_id_handback = space.id.clone();
                let space_id_finish = space.id.clone();
                let can_take_over = matches!(
                    space.status,
                    TaskSpaceStatus::Running | TaskSpaceStatus::AwaitingTakeover
                );
                let can_hand_back = matches!(
                    space.status,
                    TaskSpaceStatus::UserTakeover | TaskSpaceStatus::AwaitingTakeover
                );
                let pill_text = space
                    .action_pill
                    .clone()
                    .unwrap_or_else(|| space.status.label(is_zh).to_string());

                let card = div()
                    .id(SharedString::from(format!("fabushi-task-space-card-{idx}")))
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(if is_active {
                        TdesktopThemePalette::rgba_with_alpha(dot_hex, 0.14)
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if is_active || space.status == TaskSpaceStatus::AwaitingTakeover {
                        TdesktopThemePalette::rgba_with_alpha(dot_hex, 0.55)
                    } else {
                        ob.border_hairline()
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.select_task_space(&space_id_select, cx);
                            cx.stop_propagation();
                        }),
                    )
                    // Status dot
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(dot_hex)))
                    // Space name
                    .child(
                        div()
                            .max_w(px(120.0))
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(space.name.clone()),
                    )
                    // Tab count pill
                    .child(
                        div()
                            .px(px(4.5))
                            .py(px(0.5))
                            .rounded_full()
                            .bg(ob.bg_surface_raised())
                            .text_size(px(10.0))
                            .text_color(ob.text_muted())
                            .child(space.tab_count().to_string()),
                    )
                    // Optional bound fingerprint profile micro-pill
                    .when_some(
                        space.profile_id.as_deref().filter(|id| *id != "default"),
                        |el, pid| {
                            let hue_col = space
                                .profile_hue
                                .map(|h| browser_profile_hue_color(h, ob))
                                .unwrap_or_else(|| ob.accent());
                            let label = space
                                .profile_label
                                .clone()
                                .unwrap_or_else(|| pid.to_string());
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(0.5))
                                    .rounded_full()
                                    .bg(ob.bg_surface_raised())
                                    .border_1()
                                    .border_color(Rgba {
                                        r: hue_col.r,
                                        g: hue_col.g,
                                        b: hue_col.b,
                                        a: 0.42,
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(3.5))
                                    .child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(hue_col))
                                    .child(
                                        div()
                                            .max_w(px(64.0))
                                            .truncate()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_secondary())
                                            .child(label),
                                    ),
                            )
                        },
                    )
                    // Live 3-6 word action pill
                    .child(
                        div()
                            .max_w(px(160.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(dot_hex, 0.16))
                            .truncate()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(dot_hex))
                            .child(pill_text),
                    )
                    // 1-click 「接管」
                    .when(can_take_over, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("fabushi-space-takeover-{idx}")))
                                .h(px(19.0))
                                .px(px(6.0))
                                .rounded_full()
                                .bg(ob.bg_surface_raised())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.take_over_task_space(&space_id_takeover, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(if is_zh { "接管" } else { "Take Over" }),
                        )
                    })
                    // 1-click 「交回 Agent」
                    .when(can_hand_back, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("fabushi-space-handback-{idx}")))
                                .h(px(19.0))
                                .px(px(7.0))
                                .rounded_full()
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.hand_back_task_space(&space_id_handback, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(if is_zh { "交回 Agent" } else { "Hand Back" }),
                        )
                    })
                    // 1-click 「结束空间」
                    .child(
                        div()
                            .id(SharedString::from(format!("fabushi-space-finish-{idx}")))
                            .h(px(19.0))
                            .px(px(6.0))
                            .rounded_full()
                            .bg(ob.bg_surface_raised())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.16)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(10.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.task_spaces.request_finish_space(&space_id_finish);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "结束空间" } else { "Finish" }),
                    );

                agent_row = agent_row.child(card);
            }
        }

        let mut wrapper = div()
            .id("fabushi-task-spaces-strip")
            .w_full()
            .flex_shrink_0()
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(34.0))
                    .w_full()
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(user_pill)
                    .child(div().w(px(1.0)).h(px(16.0)).bg(ob.border_hairline()))
                    .child(agent_row),
            );

        if let Some(target) = finish_prompt_space {
            let sid_keep = target.id.clone();
            let sid_close = target.id.clone();
            let agent_tabs = target.agent_tab_count();
            let user_tabs = target.user_tab_count();
            let summary = if is_zh {
                if user_tabs > 0 {
                    format!(
                        "结束「{}」：共 {} 个 Agent 标签（{} 个用户标签将自动保留在我的空间）",
                        target.name, agent_tabs, user_tabs
                    )
                } else {
                    format!("结束「{}」：请选择如何处理该空间的 {} 个 Agent 标签", target.name, agent_tabs)
                }
            } else if user_tabs > 0 {
                format!(
                    "Finish \"{}\": {} agent tab(s) ({} user tab(s) stay protected in My Space)",
                    target.name, agent_tabs, user_tabs
                )
            } else {
                format!(
                    "Finish \"{}\": choose what to do with {} agent tab(s)",
                    target.name, agent_tabs
                )
            };

            wrapper = wrapper.child(
                div()
                    .id("fabushi-space-finish-confirm-bar")
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(ob.bg_surface_raised())
                    .border_t_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .child(summary),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("fabushi-space-finish-keep")
                                    .h(px(24.0))
                                    .px(px(9.0))
                                    .rounded(px(6.0))
                                    .bg(ob.accent())
                                    .hover(|s| s.bg(ob.accent_hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.finish_task_space(
                                                &sid_keep,
                                                FinishSpacePolicy::KeepResultPages,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(if is_zh { "保留结果页" } else { "Keep Result Page" }),
                            )
                            .child(
                                div()
                                    .id("fabushi-space-finish-close-all")
                                    .h(px(24.0))
                                    .px(px(9.0))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        0xEF4444, 0.42,
                                    ))
                                    .hover(|s| s.opacity(0.88))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xEF4444))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.finish_task_space(
                                                &sid_close,
                                                FinishSpacePolicy::CloseAllAgentTabs,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(if is_zh {
                                        "关闭全部 Agent 标签"
                                    } else {
                                        "Close All Agent Tabs"
                                    }),
                            )
                            .child(
                                div()
                                    .id("fabushi-space-finish-cancel")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(|s| s.bg(ob.hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.task_spaces.cancel_finish_space();
                                            cx.notify();
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(if is_zh { "取消" } else { "Cancel" }),
                            ),
                    ),
            );
        }

        wrapper.into_any_element()
    }
}
