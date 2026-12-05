//! Pure-Rust OS surface state models: AgentDock and BrowserDock (zero GPUI).

use openbot_contracts::avatar::{AvatarHue, AvatarMood};
use serde::{Deserialize, Serialize};

pub const AGENT_DOCK_MAX_SEATS: usize = 24;
pub const AGENT_DOCK_TUCK_DELAY_MS: u64 = 900;
pub const AGENT_DOCK_STRIP_PX: u32 = 4;
pub const AGENT_DOCK_RENDERED_STRIP_PX: u32 = 6;
pub const AGENT_DOCK_STRIP_REST_RATIO: f32 = 0.35;
pub const AGENT_DOCK_STRIP_FEEL_PX: u32 = 160;
pub const AGENT_DOCK_WIDEN_WAIT_MS: u64 = 250;
pub const AGENT_DOCK_EXTENT_SETTLE_MS: u64 = 700;
pub const AGENT_DOCK_EXTENT_SLACK_PX: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentDockPlacement {
    Left,
    Right,
    InWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentDockSeatKind {
    Agent,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDockSeat {
    pub id: String,
    pub name: String,
    pub kind: AgentDockSeatKind,
    pub avatar_seed: String,
    pub avatar_hue: Option<AvatarHue>,
    pub avatar_color: Option<String>,
    pub mood: AvatarMood,
    pub unread_count: u32,
    pub pinned: bool,
}

impl AgentDockSeat {
    pub fn agent(id: impl Into<String>, name: impl Into<String>) -> Self {
        let id_str = id.into();
        let name_str = name.into();
        Self {
            avatar_seed: id_str.clone(),
            id: id_str,
            name: name_str,
            kind: AgentDockSeatKind::Agent,
            avatar_hue: None,
            avatar_color: None,
            mood: AvatarMood::Idle,
            unread_count: 0,
            pinned: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDockState {
    pub placement: AgentDockPlacement,
    pub seats: Vec<AgentDockSeat>,
    pub idle_ms: u64,
    pub pointer_in: bool,
    pub near: bool,
    pub popover_open: bool,
    pub dragging: bool,
    pub shelf_shown: bool,
    pub menu_open: bool,
    pub active_chat_seat_id: Option<String>,
    pub reduced_motion: bool,
}

impl Default for AgentDockState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDockReport {
    pub max_seats: usize,
    pub seats_count: usize,
    pub tuck_delay_ms: u64,
    pub strip_px: u32,
    pub rendered_strip_px: u32,
    pub strip_feel_px: u32,
    pub in_use: bool,
    pub tucked: bool,
}

impl AgentDockState {
    pub fn validate_seat_count(count: usize) -> Result<(), String> {
        if count > AGENT_DOCK_MAX_SEATS {
            return Err(format!(
                "agent dock seats count ({count}) exceeds maximum limit of {AGENT_DOCK_MAX_SEATS}"
            ));
        }
        Ok(())
    }

    pub fn new() -> Self {
        Self {
            placement: AgentDockPlacement::Right,
            seats: Vec::new(),
            idle_ms: 0,
            pointer_in: false,
            near: false,
            popover_open: false,
            dragging: false,
            shelf_shown: false,
            menu_open: false,
            active_chat_seat_id: None,
            reduced_motion: false,
        }
    }

    pub fn add_seat(&mut self, seat: AgentDockSeat) -> Result<(), String> {
        Self::validate_seat_count(self.seats.len() + 1)?;
        self.seats.push(seat);
        Ok(())
    }

    pub fn set_seats(&mut self, seats: Vec<AgentDockSeat>) -> Result<(), String> {
        Self::validate_seat_count(seats.len())?;
        self.seats = seats;
        Ok(())
    }

    pub fn reorder_seat(&mut self, from_idx: usize, to_idx: usize) -> bool {
        if from_idx >= self.seats.len() || to_idx >= self.seats.len() {
            return false;
        }
        let item = self.seats.remove(from_idx);
        self.seats.insert(to_idx, item);
        true
    }

    pub const fn in_use(&self) -> bool {
        self.pointer_in
            || self.near
            || self.popover_open
            || self.dragging
            || self.shelf_shown
            || self.menu_open
    }

    pub const fn is_tucked(&self) -> bool {
        self.idle_ms >= AGENT_DOCK_TUCK_DELAY_MS && !self.in_use()
    }

    pub const fn visible_strip_width_px(&self) -> u32 {
        if self.is_tucked() {
            AGENT_DOCK_RENDERED_STRIP_PX
        } else {
            56
        }
    }

    pub fn report(&self) -> AgentDockReport {
        AgentDockReport {
            max_seats: AGENT_DOCK_MAX_SEATS,
            seats_count: self.seats.len(),
            tuck_delay_ms: AGENT_DOCK_TUCK_DELAY_MS,
            strip_px: AGENT_DOCK_STRIP_PX,
            rendered_strip_px: AGENT_DOCK_RENDERED_STRIP_PX,
            strip_feel_px: AGENT_DOCK_STRIP_FEEL_PX,
            in_use: self.in_use(),
            tucked: self.is_tucked(),
        }
    }
}

/// Renders Surface 4's screen-edge `AgentDock` (`6px` tucked edge strip or expanded seat rail
/// with plush agent/channel avatars and quick-chat popover).

pub const BROWSER_DOCK_REPLY_CLOSE_MS: u64 = 6_000;
pub const SEND_MORPH_WINDOW_MS: u64 = 1_500;
pub const HIDE_FADE_MS: u64 = 120;
pub const TAB_FADE_MS: u64 = 100;
pub const REVEAL_MS: u64 = 160;
pub const REVEAL_STAGGER_MS: u64 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserDockPhase {
    Open,
    Hiding,
    Hidden,
    Showing,
}

impl BrowserDockPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Hiding => "hiding",
            Self::Hidden => "hidden",
            Self::Showing => "showing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserDockIslandKind {
    Reply,
    Secret,
    Approval,
    Question,
    Prompt,
    Teach,
    Command,
}

impl BrowserDockIslandKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "secret" => Self::Secret,
            "approval" => Self::Approval,
            "question" => Self::Question,
            "prompt" => Self::Prompt,
            "teach" => Self::Teach,
            "command" => Self::Command,
            _ => Self::Reply,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Secret => "secret",
            Self::Approval => "approval",
            Self::Question => "question",
            Self::Prompt => "prompt",
            Self::Teach => "teach",
            Self::Command => "command",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserDockState {
    pub kind: BrowserDockIslandKind,
    pub has_question: bool,
    pub elapsed_ms: u64,
    pub send_elapsed_ms: Option<u64>,
    pub teach_recording: bool,
    pub tab_title: String,
    pub tab_url: String,
    pub message_preview: String,
    pub queued_count: usize,
}

impl Default for BrowserDockState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserDockReport {
    pub reply_close_ms: u64,
    pub send_morph_window_ms: u64,
    pub hide_fade_ms: u64,
    pub kind: String,
    pub has_question: bool,
    pub needs_answer: bool,
    pub open: bool,
    pub phase: String,
    pub teach_recording: bool,
}

impl BrowserDockState {
    pub fn new() -> Self {
        Self {
            kind: BrowserDockIslandKind::Reply,
            has_question: false,
            elapsed_ms: 0,
            send_elapsed_ms: None,
            teach_recording: false,
            tab_title: "Browser".to_string(),
            tab_url: "https://openbot.local".to_string(),
            message_preview: String::new(),
            queued_count: 0,
        }
    }

    pub const fn needs_answer(&self) -> bool {
        matches!(
            self.kind,
            BrowserDockIslandKind::Secret
                | BrowserDockIslandKind::Approval
                | BrowserDockIslandKind::Question
                | BrowserDockIslandKind::Prompt
        ) || self.has_question
    }

    pub const fn is_open(&self) -> bool {
        self.needs_answer() || self.elapsed_ms < BROWSER_DOCK_REPLY_CLOSE_MS
    }

    pub const fn phase(&self) -> BrowserDockPhase {
        if self.is_open() {
            BrowserDockPhase::Open
        } else if self.elapsed_ms < BROWSER_DOCK_REPLY_CLOSE_MS + HIDE_FADE_MS {
            BrowserDockPhase::Hiding
        } else {
            BrowserDockPhase::Hidden
        }
    }

    pub const fn in_send_morph_window(&self) -> bool {
        match self.send_elapsed_ms {
            Some(ms) => ms < SEND_MORPH_WINDOW_MS,
            None => false,
        }
    }

    pub fn report(&self) -> BrowserDockReport {
        BrowserDockReport {
            reply_close_ms: BROWSER_DOCK_REPLY_CLOSE_MS,
            send_morph_window_ms: SEND_MORPH_WINDOW_MS,
            hide_fade_ms: HIDE_FADE_MS,
            kind: self.kind.as_str().to_string(),
            has_question: self.has_question,
            needs_answer: self.needs_answer(),
            open: self.is_open(),
            phase: self.phase().as_str().to_string(),
            teach_recording: self.teach_recording,
        }
    }
}

