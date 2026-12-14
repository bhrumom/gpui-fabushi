//! Live Computer-Use 2.0 UI event bus (`ComputerStreamEventBus`) and bounded per-chat /
//! per-node action trajectory recorder (`TrajectoryStore`).
//!
//! Responsibilities:
//! - Broadcasts [`ComputerWindowStreamEventDto`] over a bounded `tokio::sync::broadcast` channel
//!   so Desktop UI chat views automatically surface chat-bound floating software windows on
//!   `StreamOpened` and `HumanCheckpointTriggered`, animate Agent cursors on `AgentCursorMoved`,
//!   and synchronize Watch <-> Interactive human takeover via `TakeoverStateChanged`.
//! - Stores bounded [`CuaTrajectoryDto`] step histories with capped thumbnails and deterministic
//!   JSON export / LLM-safe summaries (stripped of raw base64 frames).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use chrono::Utc;
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, ComputerWindowStreamEventDto, ComputerWindowStreamEventKind,
    CuaTrajectoryDto, TakeoverController, TrajectoryStepDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    StreamTargetKind, WindowStreamFrameDto, WindowStreamMode, WindowStreamTicketDto,
};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::mcp::resolve_cli_binary;

/// Default bounded capacity of the `tokio::sync::broadcast` stream event channel.
pub const DEFAULT_STREAM_EVENT_BUS_CAPACITY: usize = 256;
/// Maximum number of recent stream events retained for late-joining UI snapshots.
pub const MAX_RECENT_STREAM_EVENTS: usize = 64;
/// Default global cap on stored CUA trajectories before FIFO eviction.
pub const DEFAULT_MAX_TOTAL_TRAJECTORIES: usize = 128;
/// Default cap on steps retained inside any single [`CuaTrajectoryDto`].
pub const DEFAULT_MAX_STEPS_PER_TRAJECTORY: usize = 256;
/// Hard cap on base64 thumbnail payload retained per trajectory frame (256 KiB).
pub const MAX_TRAJECTORY_THUMBNAIL_B64_BYTES: usize = 256 * 1024;

/// Cached honest host probe of whether `ffmpeg` is available on PATH.
fn probe_ffmpeg_available() -> bool {
    static FFMPEG_FOUND: OnceLock<bool> = OnceLock::new();
    *FFMPEG_FOUND.get_or_init(|| resolve_cli_binary("ffmpeg").is_some())
}

/// Errors produced by [`TrajectoryStore`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TrajectoryStoreError {
    #[error("trajectory `{trajectory_id}` not found")]
    NotFound { trajectory_id: String },
    #[error("failed to serialize trajectory `{trajectory_id}`: {reason}")]
    SerializationFailed {
        trajectory_id: String,
        reason: String,
    },
}

/// Thread-safe `tokio::sync::broadcast` event bus emitting [`ComputerWindowStreamEventDto`]
/// events from Layer-1 orchestration to Desktop UI floating windows and observers.
pub struct ComputerStreamEventBus {
    sender: broadcast::Sender<ComputerWindowStreamEventDto>,
    recent_events: Mutex<VecDeque<ComputerWindowStreamEventDto>>,
    session_controllers: RwLock<HashMap<String, TakeoverController>>,
}

impl Default for ComputerStreamEventBus {
    fn default() -> Self {
        Self::new(DEFAULT_STREAM_EVENT_BUS_CAPACITY)
    }
}

impl ComputerStreamEventBus {
    /// Creates a new bounded broadcast bus with capacity clamped to `16..=4096`.
    pub fn new(capacity: usize) -> Self {
        let clamped = capacity.clamp(16, 4096);
        let (sender, _) = broadcast::channel(clamped);
        Self {
            sender,
            recent_events: Mutex::new(VecDeque::with_capacity(MAX_RECENT_STREAM_EVENTS)),
            session_controllers: RwLock::new(HashMap::new()),
        }
    }

    /// Subscribes to live [`ComputerWindowStreamEventDto`] broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<ComputerWindowStreamEventDto> {
        self.sender.subscribe()
    }

    /// Returns the current number of active broadcast subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }

    /// Returns the most recently observed controller (`Agent` vs `User`) for `session_id`.
    pub fn current_controller(&self, session_id: &str) -> TakeoverController {
        self.session_controllers
            .read()
            .get(session_id.trim())
            .copied()
            .unwrap_or(TakeoverController::Agent)
    }

    /// Publishes an event to all subscribers and retains a bounded recent snapshot for late joiners.
    ///
    /// Returns the number of active subscribers that received the event (`0` if none are listening).
    pub fn publish(&self, mut event: ComputerWindowStreamEventDto) -> usize {
        if event.timestamp_ms <= 0 {
            event.timestamp_ms = Utc::now().timestamp_millis();
        }
        match &event.kind {
            ComputerWindowStreamEventKind::StreamOpened { mode, .. } => {
                let controller = if mode.is_interactive() {
                    TakeoverController::User
                } else {
                    TakeoverController::Agent
                };
                self.session_controllers
                    .write()
                    .insert(event.session_id.clone(), controller);
            }
            ComputerWindowStreamEventKind::TakeoverStateChanged { controller } => {
                self.session_controllers
                    .write()
                    .insert(event.session_id.clone(), *controller);
            }
            ComputerWindowStreamEventKind::StreamClosed { .. } => {
                self.session_controllers.write().remove(&event.session_id);
            }
            _ => {}
        }

        // Keep bounded history of non-frame control/lifecycle events (avoid filling ring with raw frames).
        if !matches!(
            event.kind,
            ComputerWindowStreamEventKind::FrameUpdated { .. }
        ) {
            let mut ring = self.recent_events.lock();
            if ring.len() >= MAX_RECENT_STREAM_EVENTS {
                ring.pop_front();
            }
            ring.push_back(event.clone());
        }

        self.sender.send(event).unwrap_or(0)
    }

    /// Returns a snapshot of recent lifecycle/cursor/checkpoint events (oldest first).
    pub fn recent_events(&self) -> Vec<ComputerWindowStreamEventDto> {
        self.recent_events.lock().iter().cloned().collect()
    }

    /// Returns recent lifecycle/cursor/checkpoint events bound to `chat_id` (oldest first).
    pub fn recent_events_for_chat(&self, chat_id: u64) -> Vec<ComputerWindowStreamEventDto> {
        self.recent_events
            .lock()
            .iter()
            .filter(|ev| ev.bound_chat_id == Some(chat_id))
            .cloned()
            .collect()
    }

    /// Emits [`ComputerWindowStreamEventKind::StreamOpened`] when an Agent targets a window or sandbox.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_stream_opened(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        ticket: Option<WindowStreamTicketDto>,
        mode: WindowStreamMode,
        runtime_kind: Option<String>,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::StreamOpened {
                ticket,
                mode,
                runtime_kind,
            },
        })
    }

    /// Emits [`ComputerWindowStreamEventKind::FrameUpdated`] for a live frame update.
    pub fn emit_frame_updated(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        frame: WindowStreamFrameDto,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::FrameUpdated { frame },
        })
    }

    /// Emits [`ComputerWindowStreamEventKind::AgentCursorMoved`] during CUA pointer/semantic actions.
    pub fn emit_agent_cursor_moved(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        cursor: AgentCursorPresenceDto,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::AgentCursorMoved { cursor },
        })
    }

    /// Emits [`ComputerWindowStreamEventKind::HumanCheckpointTriggered`] when hitting login walls,
    /// CAPTCHAs, payment gates, or approval pauses requiring human takeover.
    pub fn emit_human_checkpoint(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        reason: impl Into<String>,
        message: impl Into<String>,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::HumanCheckpointTriggered {
                reason: reason.into(),
                message: message.into(),
            },
        })
    }

    /// Emits [`ComputerWindowStreamEventKind::TakeoverStateChanged`] when control transitions
    /// between [`TakeoverController::Agent`] and [`TakeoverController::User`].
    pub fn emit_takeover_state_changed(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        controller: TakeoverController,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::TakeoverStateChanged { controller },
        })
    }

    /// Emits [`ComputerWindowStreamEventKind::StreamClosed`] when a stream session terminates.
    pub fn emit_stream_closed(
        &self,
        session_id: impl Into<String>,
        bound_chat_id: Option<u64>,
        node_id: impl Into<String>,
        target: StreamTargetKind,
        reason: impl Into<String>,
    ) -> usize {
        self.publish(ComputerWindowStreamEventDto {
            session_id: session_id.into(),
            bound_chat_id,
            node_id: node_id.into(),
            target,
            timestamp_ms: Utc::now().timestamp_millis(),
            kind: ComputerWindowStreamEventKind::StreamClosed {
                reason: reason.into(),
            },
        })
    }
}

#[derive(Debug)]
struct TrajectoryRecord {
    dto: CuaTrajectoryDto,
    next_step_index: u32,
}

#[derive(Debug, Default)]
struct TrajectoryStoreInner {
    order: VecDeque<String>,
    entries: HashMap<String, TrajectoryRecord>,
    /// Most recent bounded base64 thumbnail observed per `(chat_id, node_id)` scope.
    scope_frames: HashMap<(Option<u64>, String), (i64, String)>,
}

/// Bounded in-memory per-chat and per-node store of [`CuaTrajectoryDto`] recordings for
/// Desktop Timeline/Replay UI and Agent inspection tools.
pub struct TrajectoryStore {
    max_total_trajectories: usize,
    max_steps_per_trajectory: usize,
    ffmpeg_available: AtomicBool,
    inner: RwLock<TrajectoryStoreInner>,
}

impl Default for TrajectoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TrajectoryStore {
    /// Creates a new trajectory store with safe default caps and honest host `ffmpeg` probe.
    pub fn new() -> Self {
        Self::with_limits_and_ffmpeg(
            DEFAULT_MAX_TOTAL_TRAJECTORIES,
            DEFAULT_MAX_STEPS_PER_TRAJECTORY,
            probe_ffmpeg_available(),
        )
    }

    /// Creates a trajectory store with custom capacity limits (clamped to >= 1).
    pub fn with_limits(max_total_trajectories: usize, max_steps_per_trajectory: usize) -> Self {
        Self::with_limits_and_ffmpeg(
            max_total_trajectories,
            max_steps_per_trajectory,
            probe_ffmpeg_available(),
        )
    }

    /// Creates a trajectory store with explicit capacity limits and `ffmpeg` availability flag.
    pub fn with_limits_and_ffmpeg(
        max_total_trajectories: usize,
        max_steps_per_trajectory: usize,
        ffmpeg_available: bool,
    ) -> Self {
        Self {
            max_total_trajectories: max_total_trajectories.max(1),
            max_steps_per_trajectory: max_steps_per_trajectory.max(1),
            ffmpeg_available: AtomicBool::new(ffmpeg_available),
            inner: RwLock::new(TrajectoryStoreInner::default()),
        }
    }

    /// Returns whether local `ffmpeg` trajectory video rendering was detected on this host.
    pub fn ffmpeg_available(&self) -> bool {
        self.ffmpeg_available.load(Ordering::Relaxed)
    }

    /// Updates cached `ffmpeg` availability flag (for example after an async host probe).
    pub fn set_ffmpeg_available(&self, available: bool) {
        self.ffmpeg_available.store(available, Ordering::Relaxed);
    }

    /// Starts a new trajectory bound to an optional `chat_id` and `node_id`.
    pub fn start_trajectory(
        &self,
        chat_id: Option<u64>,
        node_id: impl Into<String>,
        title: impl Into<String>,
    ) -> CuaTrajectoryDto {
        let trajectory_id = format!("traj_{}", Uuid::new_v4().simple());
        let node_clean = {
            let s = node_id.into();
            let t = s.trim();
            if t.is_empty() {
                "local:desktop".to_string()
            } else {
                t.to_string()
            }
        };
        let title_clean = {
            let s = title.into();
            let t = s.trim();
            if t.is_empty() {
                format!("CUA Session ({node_clean})")
            } else {
                t.to_string()
            }
        };
        let dto = CuaTrajectoryDto {
            trajectory_id: trajectory_id.clone(),
            chat_id,
            node_id: node_clean,
            title: title_clean,
            started_at_ms: Utc::now().timestamp_millis(),
            ended_at_ms: None,
            steps: Vec::new(),
            ffmpeg_render_available: self.ffmpeg_available(),
        };

        let mut guard = self.inner.write();
        while guard.order.len() >= self.max_total_trajectories {
            if let Some(evicted) = guard.order.pop_front() {
                guard.entries.remove(&evicted);
            } else {
                break;
            }
        }
        guard.order.push_back(trajectory_id.clone());
        guard.entries.insert(
            trajectory_id,
            TrajectoryRecord {
                dto: dto.clone(),
                next_step_index: 0,
            },
        );
        dto
    }

    /// Appends a bounded step to an existing trajectory, assigning a monotonic `step_index`
    /// and dropping oversized base64 thumbnails above [`MAX_TRAJECTORY_THUMBNAIL_B64_BYTES`].
    pub fn record_step(
        &self,
        trajectory_id: &str,
        mut step: TrajectoryStepDto,
    ) -> Result<TrajectoryStepDto, TrajectoryStoreError> {
        let key = trajectory_id.trim();
        let mut guard = self.inner.write();
        let Some(rec) = guard.entries.get_mut(key) else {
            return Err(TrajectoryStoreError::NotFound {
                trajectory_id: key.to_string(),
            });
        };
        step.step_index = rec.next_step_index;
        rec.next_step_index = rec.next_step_index.saturating_add(1);
        if step.timestamp_ms <= 0 {
            step.timestamp_ms = Utc::now().timestamp_millis();
        }
        cap_step_thumbnails(&mut step);
        if rec.dto.steps.len() >= self.max_steps_per_trajectory {
            rec.dto.steps.remove(0);
        }
        rec.dto.steps.push(step.clone());
        Ok(step)
    }

    /// Caches a bounded observed frame for `(chat_id, node_id)` and backfills the latest
    /// step's missing `after_frame_b64` when recorded shortly before this frame arrived.
    pub fn note_scope_frame(&self, chat_id: Option<u64>, node_id: &str, raw_frame: &str) {
        let Some(clean) = sanitize_bounded_thumbnail(raw_frame) else {
            return;
        };
        let node_clean = node_id.trim();
        let node_key = if node_clean.is_empty() {
            "local:desktop".to_string()
        } else {
            node_clean.to_string()
        };
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.write();
        if guard.scope_frames.len() >= 64
            && !guard.scope_frames.contains_key(&(chat_id, node_key.clone()))
        {
            if let Some(oldest_k) = guard
                .scope_frames
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                guard.scope_frames.remove(&oldest_k);
            }
        }
        guard
            .scope_frames
            .insert((chat_id, node_key.clone()), (now_ms, clean.clone()));

        let matching_id = guard.order.iter().rev().find_map(|id| {
            let rec = guard.entries.get(id)?;
            if rec.dto.ended_at_ms.is_none()
                && rec.dto.chat_id == chat_id
                && rec.dto.node_id == node_key
            {
                Some(id.clone())
            } else {
                None
            }
        });
        if let Some(tid) = matching_id {
            if let Some(rec) = guard.entries.get_mut(&tid) {
                if let Some(last_step) = rec.dto.steps.last_mut() {
                    if last_step.after_frame_b64.is_none()
                        && now_ms.saturating_sub(last_step.timestamp_ms) <= 10_000
                    {
                        last_step.after_frame_b64 = Some(clean);
                    }
                }
            }
        }
    }

    /// Appends a step to the latest open trajectory matching `(chat_id, node_id)`, creating one
    /// automatically if no open trajectory exists for that scope.
    pub fn record_step_for_scope(
        &self,
        chat_id: Option<u64>,
        node_id: &str,
        title_hint: &str,
        mut step: TrajectoryStepDto,
    ) -> (String, TrajectoryStepDto) {
        let node_clean = node_id.trim();
        let node_key = if node_clean.is_empty() {
            "local:desktop"
        } else {
            node_clean
        };
        let now_ms = Utc::now().timestamp_millis();
        let (existing_id, cached_before) = {
            let guard = self.inner.read();
            let eid = guard.order.iter().rev().find_map(|id| {
                let rec = guard.entries.get(id)?;
                if rec.dto.ended_at_ms.is_none()
                    && rec.dto.chat_id == chat_id
                    && rec.dto.node_id == node_key
                {
                    Some(id.clone())
                } else {
                    None
                }
            });
            let before = if step.before_frame_b64.is_none() {
                guard
                    .scope_frames
                    .get(&(chat_id, node_key.to_string()))
                    .filter(|(ts, _)| now_ms.saturating_sub(*ts) <= 60_000)
                    .map(|(_, frame)| frame.clone())
            } else {
                None
            };
            (eid, before)
        };

        if step.before_frame_b64.is_none() {
            step.before_frame_b64 = cached_before;
        }
        let traj_id = match existing_id {
            Some(id) => id,
            None => self.start_trajectory(chat_id, node_key, title_hint).trajectory_id,
        };
        let recorded = self
            .record_step(&traj_id, step.clone())
            .unwrap_or(step);
        if let Some(ref after) = recorded.after_frame_b64 {
            let mut guard = self.inner.write();
            guard
                .scope_frames
                .insert((chat_id, node_key.to_string()), (now_ms, after.clone()));
        }
        (traj_id, recorded)
    }

    /// Marks a trajectory as finished by recording `ended_at_ms`.
    pub fn finish_trajectory(
        &self,
        trajectory_id: &str,
    ) -> Result<CuaTrajectoryDto, TrajectoryStoreError> {
        let key = trajectory_id.trim();
        let mut guard = self.inner.write();
        let Some(rec) = guard.entries.get_mut(key) else {
            return Err(TrajectoryStoreError::NotFound {
                trajectory_id: key.to_string(),
            });
        };
        if rec.dto.ended_at_ms.is_none() {
            rec.dto.ended_at_ms = Some(Utc::now().timestamp_millis());
        }
        Ok(rec.dto.clone())
    }

    /// Retrieves a full trajectory by ID.
    pub fn get(&self, trajectory_id: &str) -> Option<CuaTrajectoryDto> {
        let guard = self.inner.read();
        guard
            .entries
            .get(trajectory_id.trim())
            .map(|r| r.dto.clone())
    }

    /// Lists trajectories bound to `chat_id` (newest first).
    pub fn list_for_chat(&self, chat_id: u64) -> Vec<CuaTrajectoryDto> {
        let guard = self.inner.read();
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.entries.get(id))
            .filter(|rec| rec.dto.chat_id == Some(chat_id))
            .map(|rec| rec.dto.clone())
            .collect()
    }

    /// Lists trajectories recorded for `node_id` (newest first).
    pub fn list_for_node(&self, node_id: &str) -> Vec<CuaTrajectoryDto> {
        let needle = node_id.trim();
        let guard = self.inner.read();
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.entries.get(id))
            .filter(|rec| rec.dto.node_id == needle)
            .map(|rec| rec.dto.clone())
            .collect()
    }

    /// Lists all stored trajectories (newest first).
    pub fn list_all(&self) -> Vec<CuaTrajectoryDto> {
        let guard = self.inner.read();
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.entries.get(id))
            .map(|rec| rec.dto.clone())
            .collect()
    }

    /// Returns the total number of stored trajectories.
    pub fn len(&self) -> usize {
        self.inner.read().entries.len()
    }

    /// Returns `true` when no trajectories are stored.
    pub fn is_empty(&self) -> bool {
        self.inner.read().entries.is_empty()
    }

    /// Exports a trajectory as pretty-printed JSON suitable for replay archival.
    pub fn export_json(&self, trajectory_id: &str) -> Result<String, TrajectoryStoreError> {
        let dto = self.get(trajectory_id).ok_or_else(|| {
            TrajectoryStoreError::NotFound {
                trajectory_id: trajectory_id.trim().to_string(),
            }
        })?;
        serde_json::to_string_pretty(&dto).map_err(|err| {
            TrajectoryStoreError::SerializationFailed {
                trajectory_id: dto.trajectory_id,
                reason: err.to_string(),
            }
        })
    }

    /// Produces a compact LLM-safe JSON summary for a trajectory (omits raw base64 frame blobs).
    pub fn summarize_for_llm(&self, trajectory_id: &str) -> Result<Value, TrajectoryStoreError> {
        let dto = self.get(trajectory_id).ok_or_else(|| {
            TrajectoryStoreError::NotFound {
                trajectory_id: trajectory_id.trim().to_string(),
            }
        })?;
        Ok(trajectory_summary_json(&dto))
    }
}

/// Converts a [`CuaTrajectoryDto`] into a compact summary JSON object with frame blobs omitted.
pub fn trajectory_summary_json(dto: &CuaTrajectoryDto) -> Value {
    let steps: Vec<Value> = dto
        .steps
        .iter()
        .map(|s| {
            json!({
                "step_index": s.step_index,
                "timestamp_ms": s.timestamp_ms,
                "action_name": s.action_name,
                "target_summary": s.target_summary,
                "cursor_x": s.cursor_x,
                "cursor_y": s.cursor_y,
                "delivery_mode": s.delivery_mode.as_str(),
                "has_before_frame": s.before_frame_b64.is_some(),
                "has_after_frame": s.after_frame_b64.is_some(),
                "has_click_marker_frame": s.click_marker_frame_b64.is_some(),
                "verify_passed": s.verify_passed,
                "verify_summary": s.verify_summary,
                "duration_ms": s.duration_ms,
            })
        })
        .collect();
    json!({
        "trajectory_id": dto.trajectory_id,
        "chat_id": dto.chat_id,
        "node_id": dto.node_id,
        "title": dto.title,
        "started_at_ms": dto.started_at_ms,
        "ended_at_ms": dto.ended_at_ms,
        "step_count": dto.steps.len(),
        "ffmpeg_render_available": dto.ffmpeg_render_available,
        "steps": steps,
    })
}

fn sanitize_bounded_thumbnail(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed
        .strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(',').map(|(_, b)| b.trim()))
        .unwrap_or(trimmed);
    if clean.is_empty() || clean.len() > MAX_TRAJECTORY_THUMBNAIL_B64_BYTES {
        return None;
    }
    Some(clean.to_string())
}

fn cap_step_thumbnails(step: &mut TrajectoryStepDto) {
    step.before_frame_b64 = step
        .before_frame_b64
        .as_deref()
        .and_then(sanitize_bounded_thumbnail);
    step.after_frame_b64 = step
        .after_frame_b64
        .as_deref()
        .and_then(sanitize_bounded_thumbnail);
    step.click_marker_frame_b64 = step
        .click_marker_frame_b64
        .as_deref()
        .and_then(sanitize_bounded_thumbnail);
}
