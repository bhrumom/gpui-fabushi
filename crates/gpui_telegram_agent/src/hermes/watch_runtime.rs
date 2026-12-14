//! Event-driven Active Sleep & Reactive Wake-Up runtime for autonomous Fabushi bots.
//!
//! Eliminates wasteful LLM polling loops (`process_poll`, `browser_snapshot`, `browser_wait_for`)
//! by letting bots register structured watch targets (background terminal processes, browser tabs,
//! workspace files, HTTP endpoints, or timers), enter zero-token Active Sleep, stream live task
//! status & numbered output into the desktop UI's Background Tasks popover/pane, and automatically
//! wake the bot with a structured `[REACTIVE_WAKEUP]` payload when the observed target completes,
//! stabilizes, changes, stalls, or encounters a browser anomaly.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bot_browser::backend::BrowserHealthState;
use bot_browser::script_app::BrowserControlMode;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use super::browser_session::BrowserSessionRegistry;
use super::tools_terminal::{ProcessEvent, ProcessRegistry};

const MAX_RETAINED_TASKS: usize = 48;
const MAX_OUTPUT_LINES_PER_TASK: usize = 2_000;
const MAX_ACTIVE_WATCHES_PER_SESSION: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchTaskKind {
    Terminal,
    Browser,
    File,
    Http,
    Timer,
    Composite,
}

impl WatchTaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Browser => "browser",
            Self::File => "file",
            Self::Http => "http",
            Self::Timer => "timer",
            Self::Composite => "composite",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchTaskStatus {
    Running,
    Watching,
    Completed,
    AnomalyDetected,
    TimedOut,
    Cancelled,
}

impl WatchTaskStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Watching)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Watching => "watching",
            Self::Completed => "completed",
            Self::AnomalyDetected => "anomaly_detected",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupReason {
    ConditionMet,
    ProcessExited,
    OutputMatched,
    BrowserConditionMet,
    BrowserTextStabilized,
    BrowserAnomaly,
    FileChanged,
    HttpReady,
    TimerElapsed,
    Stalled,
    TimedOut,
    ManualWake,
}

impl WakeupReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConditionMet => "condition_met",
            Self::ProcessExited => "process_exited",
            Self::OutputMatched => "output_matched",
            Self::BrowserConditionMet => "browser_condition_met",
            Self::BrowserTextStabilized => "browser_text_stabilized",
            Self::BrowserAnomaly => "browser_anomaly",
            Self::FileChanged => "file_changed",
            Self::HttpReady => "http_ready",
            Self::TimerElapsed => "timer_elapsed",
            Self::Stalled => "stalled",
            Self::TimedOut => "timed_out",
            Self::ManualWake => "manual_wake",
        }
    }

    pub fn is_anomaly_or_timeout(self) -> bool {
        matches!(self, Self::BrowserAnomaly | Self::Stalled | Self::TimedOut)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum FileWatchCondition {
    Exists,
    Modified,
    SizeStable {
        #[serde(default = "default_file_stable_secs")]
        stable_secs: u64,
    },
    Contains {
        needle: String,
    },
}

fn default_file_stable_secs() -> u64 {
    3
}

fn default_true() -> bool {
    true
}

fn default_browser_poll_ms() -> u64 {
    1_500
}

fn default_http_poll_ms() -> u64 {
    2_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatchTarget {
    TerminalProcess {
        process_id: String,
        #[serde(default)]
        command: String,
        #[serde(default = "default_true")]
        wake_on_exit: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdout_pattern: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stderr_pattern: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stall_timeout_secs: Option<u64>,
    },
    BrowserTab {
        #[serde(default)]
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector_present: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector_gone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_absent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_stable_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_changed_from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        js_condition: Option<String>,
        #[serde(default = "default_true")]
        wake_on_anomaly: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stall_timeout_secs: Option<u64>,
        #[serde(default = "default_browser_poll_ms")]
        poll_interval_ms: u64,
    },
    FilePath {
        path: String,
        condition: FileWatchCondition,
    },
    HttpEndpoint {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_contains: Option<String>,
        #[serde(default)]
        wake_on_error: bool,
        #[serde(default = "default_http_poll_ms")]
        poll_interval_ms: u64,
    },
    Timer {
        delay_secs: u64,
    },
}

impl WatchTarget {
    pub fn kind(&self) -> WatchTaskKind {
        match self {
            Self::TerminalProcess { .. } => WatchTaskKind::Terminal,
            Self::BrowserTab { .. } => WatchTaskKind::Browser,
            Self::FilePath { .. } => WatchTaskKind::File,
            Self::HttpEndpoint { .. } => WatchTaskKind::Http,
            Self::Timer { .. } => WatchTaskKind::Timer,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::TerminalProcess {
                process_id,
                command,
                stdout_pattern,
                stderr_pattern,
                ..
            } => {
                let mut parts = vec![format!("terminal:{process_id}")];
                if !command.trim().is_empty() {
                    parts.push(truncate_str(command.trim(), 60));
                }
                if let Some(p) = stdout_pattern {
                    parts.push(format!("stdout~={p}"));
                }
                if let Some(p) = stderr_pattern {
                    parts.push(format!("stderr~={p}"));
                }
                parts.join(" · ")
            }
            Self::BrowserTab {
                session_id,
                selector_present,
                selector_gone,
                text_contains,
                text_absent,
                text_stable_secs,
                url_contains,
                ..
            } => {
                let mut conds = Vec::new();
                if let Some(s) = selector_present {
                    conds.push(format!("selector_present={s}"));
                }
                if let Some(s) = selector_gone {
                    conds.push(format!("selector_gone={s}"));
                }
                if let Some(t) = text_contains {
                    conds.push(format!("text_contains={t}"));
                }
                if let Some(t) = text_absent {
                    conds.push(format!("text_absent={t}"));
                }
                if let Some(secs) = text_stable_secs {
                    conds.push(format!("text_stable={secs}s"));
                }
                if let Some(u) = url_contains {
                    conds.push(format!("url_contains={u}"));
                }
                if conds.is_empty() {
                    conds.push("health/change watch".to_owned());
                }
                format!("browser({session_id}): {}", conds.join(", "))
            }
            Self::FilePath { path, condition } => {
                format!("file({path}): {condition:?}")
            }
            Self::HttpEndpoint {
                url, expect_status, ..
            } => {
                format!(
                    "http({url}, status={})",
                    expect_status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "2xx".to_owned())
                )
            }
            Self::Timer { delay_secs } => format!("timer({delay_secs}s)"),
        }
    }
}

/// Snapshot of a background/watched task rendered in the desktop UI's Antigravity-style
/// bottom `"N tasks running"` popover and right-side `Background Task Output` viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundWatchTask {
    pub watch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_agent_id: Option<String>,
    pub session_id: String,
    pub title: String,
    pub kind: WatchTaskKind,
    pub status: WatchTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_url: Option<String>,
    #[serde(default)]
    pub resume_goal: String,
    #[serde(default)]
    pub target_summary: String,
    pub auto_wake: bool,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub output_lines: Vec<String>,
    #[serde(default)]
    pub last_status_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wakeup_reason: Option<WakeupReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wakeup_summary: Option<String>,
}

impl BackgroundWatchTask {
    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }
}

/// Event emitted when a watched target completes, changes, stabilizes, stalls, or encounters an anomaly,
/// waking the sleeping bot to resume autonomously.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeupEvent {
    pub watch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_agent_id: Option<String>,
    pub session_id: String,
    pub title: String,
    pub kind: WatchTaskKind,
    pub reason: WakeupReason,
    pub resume_goal: String,
    pub summary: String,
    pub payload: Value,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<String>,
}

impl WakeupEvent {
    /// Builds a structured system-injected continuation prompt fed directly into the bot's next turn.
    pub fn build_wakeup_prompt(&self) -> String {
        let elapsed_s = self.elapsed_ms / 1000;
        let payload_str = serde_json::to_string_pretty(&self.payload)
            .map(|s| truncate_str(&s, 3600))
            .unwrap_or_else(|_| "{}".to_owned());
        let mut out = format!(
            "[REACTIVE_WAKEUP]\nwatch_id: {}\ntask: {}\nkind: {}\nreason: {}\nelapsed: {}s\nresume_goal: {}\nsummary: {}\n",
            self.watch_id,
            self.title,
            self.kind.as_str(),
            self.reason.as_str(),
            elapsed_s,
            self.resume_goal,
            self.summary
        );
        if let Some(ref next) = self.suggested_next_action {
            out.push_str(&format!("suggested_next_action: {next}\n"));
        }
        out.push_str(&format!("payload:\n```json\n{payload_str}\n```\n"));
        if self.reason == WakeupReason::BrowserAnomaly {
            out.push_str(
                "Instruction: A browser anomaly or freeze was detected. Inspect the payload, run `browser_health` with an appropriate recovery action (`reload`, `hard_reload`, `dismiss_dialog`, `restart_tab`, or `restart_engine`) if needed, verify the page recovered, and continue executing `resume_goal`. Do NOT ask the user to manually type 'continue'.",
            );
        } else if self.reason == WakeupReason::Stalled || self.reason == WakeupReason::TimedOut {
            out.push_str(
                "Instruction: The observed task stalled or reached its watch timeout. Diagnose whether it is still making progress or stuck, recover/retry or re-enter `sleep_and_watch` with an updated condition if genuinely still running, or report concrete findings to the user.",
            );
        } else {
            out.push_str(
                "Instruction: The watched background task has completed or triggered your wake condition. Immediately inspect the result above and continue executing `resume_goal` autonomously without asking the user to reply 'continue'.",
            );
        }
        out
    }
}

/// Real-time events pushed by [`WatchRuntime`] to desktop UI and bot wakeup coordinators.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatchRuntimeEvent {
    TaskUpdated(BackgroundWatchTask),
    TaskOutputAppended {
        watch_id: String,
        new_lines: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_note: Option<String>,
        updated_at_ms: i64,
    },
    TaskWoken(WakeupEvent),
    TaskCancelled {
        watch_id: String,
    },
}

/// Instruction attached to a `HermesToolResult` telling `HermesEngine::run_agent_loop` to
/// cleanly suspend the current turn into zero-token Active Sleep without wasting an extra LLM call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSuspendSpec {
    pub watch_id: String,
    pub label: String,
    pub resume_goal: String,
    pub targets_summary: String,
    pub timeout_secs: u64,
    pub user_message: String,
}

#[derive(Debug, Clone)]
pub struct RegisterWatchRequest {
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub bound_agent_id: Option<String>,
    pub session_id: String,
    pub title: String,
    pub resume_goal: String,
    pub targets: Vec<WatchTarget>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone)]
pub struct RegisterBackgroundProcessRequest {
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub bound_agent_id: Option<String>,
    pub session_id: String,
    pub process_id: String,
    pub command: String,
    pub cwd: String,
    pub title: Option<String>,
    pub auto_wake: bool,
    pub resume_goal: Option<String>,
    pub timeout_secs: u64,
    pub stall_timeout_secs: Option<u64>,
}

enum ControlSignal {
    Cancel,
    ManualWake,
}

struct ActiveWatchHandle {
    control_tx: Option<oneshot::Sender<ControlSignal>>,
    processes: Option<Arc<ProcessRegistry>>,
    process_id: Option<String>,
}

struct RuntimeInner {
    tasks: HashMap<String, BackgroundWatchTask>,
    order: VecDeque<String>,
    /// Maps `process_id -> watch_id` so upgrading a passive background process into an
    /// active `sleep_and_watch` updates the same UI task row instead of creating duplicates.
    process_to_watch: HashMap<String, String>,
    handles: HashMap<String, ActiveWatchHandle>,
}

/// Unified event-driven watch & wake-up coordinator shared across `FabushiBotHost`,
/// all per-bot `HermesEngine` instances, and the GPUI Desktop shell.
pub struct WatchRuntime {
    next_id: AtomicU64,
    inner: Arc<Mutex<RuntimeInner>>,
    event_tx: broadcast::Sender<WatchRuntimeEvent>,
}

impl WatchRuntime {
    pub fn new() -> Arc<Self> {
        let (event_tx, _) = broadcast::channel(512);
        Arc::new(Self {
            next_id: AtomicU64::new(1),
            inner: Arc::new(Mutex::new(RuntimeInner {
                tasks: HashMap::new(),
                order: VecDeque::new(),
                process_to_watch: HashMap::new(),
                handles: HashMap::new(),
            })),
            event_tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WatchRuntimeEvent> {
        self.event_tx.subscribe()
    }

    pub fn list_tasks(
        &self,
        chat_id: Option<i64>,
        session_id: Option<&str>,
        active_only: bool,
    ) -> Vec<BackgroundWatchTask> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.tasks.get(id))
            .filter(|t| !active_only || t.is_active())
            .filter(|t| chat_id.is_none_or(|cid| t.chat_id == Some(cid)))
            .filter(|t| session_id.is_none_or(|sid| t.session_id == sid))
            .cloned()
            .collect()
    }

    pub fn get_task(&self, watch_id: &str) -> Option<BackgroundWatchTask> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tasks.get(watch_id).cloned())
    }

    pub fn active_summary_for_session(&self, session_id: &str) -> Vec<String> {
        self.list_tasks(None, Some(session_id), true)
            .into_iter()
            .map(|t| {
                format!(
                    "- [{}] ({}, {}) {} — {}",
                    t.watch_id,
                    t.kind.as_str(),
                    t.status.as_str(),
                    t.title,
                    t.last_status_note
                )
            })
            .collect()
    }

    /// Returns the most recent active watch task optionally filtered by `bot_id` and `kind_filter`.
    pub fn latest_active_task_for_bot(
        &self,
        bot_id: Option<i64>,
        kind_filter: Option<WatchTaskKind>,
    ) -> Option<BackgroundWatchTask> {
        let guard = self.inner.lock().ok()?;
        let kind_matches = |t: &BackgroundWatchTask| {
            kind_filter.is_none_or(|k| t.kind == k || t.kind == WatchTaskKind::Composite)
        };
        if let Some(bid) = bot_id {
            if let Some(task) = guard
                .order
                .iter()
                .rev()
                .filter_map(|id| guard.tasks.get(id))
                .find(|t| t.is_active() && t.bot_id == Some(bid) && kind_matches(t))
            {
                return Some(task.clone());
            }
        }
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.tasks.get(id))
            .find(|t| t.is_active() && kind_matches(t))
            .cloned()
    }

    /// Resolves a tracked [`BackgroundWatchTask`] for a Tier-0 proactive probe by exact
    /// `watch_id`/`process_id`/`browser_session_id` match first, then by bot-scoped wildcard
    /// (`"*"` / `"latest"`) or target substring match across URL/command/title/summary.
    pub fn find_task_for_probe(
        &self,
        kind_filter: Option<WatchTaskKind>,
        target: &str,
        bot_id: Option<i64>,
    ) -> Option<BackgroundWatchTask> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed == "*" || trimmed.eq_ignore_ascii_case("latest") {
            return self.latest_active_task_for_bot(bot_id, kind_filter);
        }

        let guard = self.inner.lock().ok()?;
        if let Some(exact) = guard.tasks.get(trimmed) {
            return Some(exact.clone());
        }
        if let Some(mapped_watch_id) = guard.process_to_watch.get(trimmed) {
            if let Some(task) = guard.tasks.get(mapped_watch_id) {
                return Some(task.clone());
            }
        }

        let kind_matches = |t: &BackgroundWatchTask| {
            kind_filter.is_none_or(|k| t.kind == k || t.kind == WatchTaskKind::Composite)
        };

        // Pass 1: exact process_id or browser_session_id match (newest first).
        if let Some(found) = guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.tasks.get(id))
            .find(|t| {
                t.process_id.as_deref() == Some(trimmed)
                    || t.browser_session_id.as_deref() == Some(trimmed)
            })
        {
            return Some(found.clone());
        }

        // Pass 2: case-insensitive substring match against browser_url, command, title, or target_summary
        // preferring tasks owned by `bot_id` first when provided.
        let lower = trimmed.to_ascii_lowercase();
        let matches_target = |t: &BackgroundWatchTask| -> bool {
            kind_matches(t)
                && (t
                    .browser_url
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(&lower))
                    || t.command
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&lower))
                    || t.title.to_ascii_lowercase().contains(&lower)
                    || t.target_summary.to_ascii_lowercase().contains(&lower))
        };

        if let Some(bid) = bot_id {
            if let Some(found) = guard
                .order
                .iter()
                .rev()
                .filter_map(|id| guard.tasks.get(id))
                .find(|t| t.bot_id == Some(bid) && matches_target(t))
            {
                return Some(found.clone());
            }
        }

        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.tasks.get(id))
            .find(|t| matches_target(t))
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn record_task_snapshot_for_test(&self, task: BackgroundWatchTask) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(ref pid) = task.process_id {
                guard
                    .process_to_watch
                    .insert(pid.clone(), task.watch_id.clone());
            }
            Self::insert_task_locked(&mut guard, task);
        }
    }

    /// Registers a newly spawned background terminal process so it immediately appears in the
    /// Antigravity-style Background Tasks UI and streams numbered output lines in real time.
    pub fn register_background_process(
        self: &Arc<Self>,
        req: RegisterBackgroundProcessRequest,
        processes: Arc<ProcessRegistry>,
    ) -> Result<BackgroundWatchTask, String> {
        let now_ms = Utc::now().timestamp_millis();
        let watch_id = format!("watch_{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| derive_command_title(&req.command));
        let resume_goal = req.resume_goal.clone().unwrap_or_else(|| {
            format!(
                "Inspect result of `{}` and continue",
                truncate_str(&req.command, 60)
            )
        });

        let task = BackgroundWatchTask {
            watch_id: watch_id.clone(),
            chat_id: req.chat_id,
            bot_id: req.bot_id,
            bound_agent_id: req.bound_agent_id,
            session_id: req.session_id,
            title: title.clone(),
            kind: WatchTaskKind::Terminal,
            status: if req.auto_wake {
                WatchTaskStatus::Watching
            } else {
                WatchTaskStatus::Running
            },
            command: Some(req.command.clone()),
            cwd: Some(req.cwd.clone()),
            process_id: Some(req.process_id.clone()),
            browser_session_id: None,
            browser_url: None,
            resume_goal,
            target_summary: format!(
                "terminal:{} · {}",
                req.process_id,
                truncate_str(&req.command, 60)
            ),
            auto_wake: req.auto_wake,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            timeout_secs: req.timeout_secs.clamp(5, 3600),
            exit_code: None,
            output_lines: Vec::new(),
            last_status_note: "运行中...".to_owned(),
            wakeup_reason: None,
            wakeup_summary: None,
        };

        let (ctrl_tx, ctrl_rx) = oneshot::channel::<ControlSignal>();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "WatchRuntime mutex poisoned".to_owned())?;
            Self::insert_task_locked(&mut guard, task.clone());
            guard
                .process_to_watch
                .insert(req.process_id.clone(), watch_id.clone());
            guard.handles.insert(
                watch_id.clone(),
                ActiveWatchHandle {
                    control_tx: Some(ctrl_tx),
                    processes: Some(Arc::clone(&processes)),
                    process_id: Some(req.process_id.clone()),
                },
            );
        }
        let _ = self
            .event_tx
            .send(WatchRuntimeEvent::TaskUpdated(task.clone()));

        let rt = Arc::clone(self);
        let wid = watch_id.clone();
        let target = WatchTarget::TerminalProcess {
            process_id: req.process_id,
            command: req.command,
            wake_on_exit: true,
            stdout_pattern: None,
            stderr_pattern: None,
            stall_timeout_secs: req.stall_timeout_secs,
        };
        let timeout_secs = task.timeout_secs;
        tokio::spawn(async move {
            rt.run_watch_loop(
                wid,
                vec![target],
                timeout_secs,
                ctrl_rx,
                Some(processes),
                None,
                None,
            )
            .await;
        });

        Ok(task)
    }

    /// Registers one or more watch targets for Active Sleep & Reactive Wake-Up.
    /// Returns the live task record and a [`TurnSuspendSpec`] to suspend the current AI turn.
    pub fn register_watch(
        self: &Arc<Self>,
        req: RegisterWatchRequest,
        processes: Arc<ProcessRegistry>,
        browser_sessions: Option<Arc<BrowserSessionRegistry>>,
        http_client: Option<reqwest::Client>,
    ) -> Result<(BackgroundWatchTask, TurnSuspendSpec), String> {
        if req.targets.is_empty() {
            return Err("sleep_and_watch requires at least one watch target".to_owned());
        }
        let timeout_secs = req.timeout_secs.clamp(5, 3600);

        // If watching a single already-tracked background terminal process, cancel its passive
        // watcher and upgrade that existing task row into an auto-wake watch cleanly.
        let mut reuse_watch_id: Option<String> = None;
        let mut existing_output_lines: Vec<String> = Vec::new();
        let mut existing_cwd: Option<String> = None;
        let mut existing_command: Option<String> = None;
        if req.targets.len() == 1 {
            if let WatchTarget::TerminalProcess { ref process_id, .. } = req.targets[0] {
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(prev_id) = guard.process_to_watch.get(process_id).cloned() {
                        if let Some(handle) = guard.handles.remove(&prev_id) {
                            if let Some(tx) = handle.control_tx {
                                let _ = tx.send(ControlSignal::Cancel);
                            }
                        }
                        if let Some(prev_task) = guard.tasks.get(&prev_id) {
                            existing_output_lines = prev_task.output_lines.clone();
                            existing_cwd = prev_task.cwd.clone();
                            existing_command = prev_task.command.clone();
                        }
                        reuse_watch_id = Some(prev_id);
                    }
                }
            }
        }

        // Enforce active watch cap per session.
        {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "WatchRuntime mutex poisoned".to_owned())?;
            let active_for_session = guard
                .tasks
                .values()
                .filter(|t| {
                    t.session_id == req.session_id
                        && t.is_active()
                        && t.auto_wake
                        && reuse_watch_id.as_deref() != Some(t.watch_id.as_str())
                })
                .count();
            if active_for_session >= MAX_ACTIVE_WATCHES_PER_SESSION {
                return Err(format!(
                    "Session '{}' already has {active_for_session} active watches (max {MAX_ACTIVE_WATCHES_PER_SESSION}); cancel an existing watch first",
                    req.session_id
                ));
            }
        }

        let watch_id = reuse_watch_id
            .unwrap_or_else(|| format!("watch_{}", self.next_id.fetch_add(1, Ordering::SeqCst)));

        let kind = if req.targets.len() == 1 {
            req.targets[0].kind()
        } else {
            WatchTaskKind::Composite
        };

        let mut command = existing_command;
        let mut process_id_opt = None;
        let mut browser_session_id = None;
        let mut browser_url = None;
        for t in &req.targets {
            match t {
                WatchTarget::TerminalProcess {
                    process_id,
                    command: cmd,
                    ..
                } => {
                    process_id_opt = Some(process_id.clone());
                    if command.is_none() && !cmd.trim().is_empty() {
                        command = Some(cmd.clone());
                    }
                }
                WatchTarget::BrowserTab {
                    session_id,
                    url_hint,
                    ..
                } => {
                    browser_session_id = Some(session_id.clone());
                    if browser_url.is_none() {
                        browser_url = url_hint.clone();
                    }
                }
                WatchTarget::FilePath { path, .. } => {
                    if command.is_none() {
                        command = Some(format!("watch file {path}"));
                    }
                }
                WatchTarget::HttpEndpoint { url, .. } => {
                    if command.is_none() {
                        command = Some(format!("GET {url}"));
                    }
                }
                WatchTarget::Timer { delay_secs } => {
                    if command.is_none() {
                        command = Some(format!("timer {delay_secs}s"));
                    }
                }
            }
        }

        if let Some(ref pid) = process_id_opt {
            if let Ok(snap) = processes.snapshot_full(pid) {
                if command.is_none() {
                    command = Some(snap.command.clone());
                }
                if existing_cwd.is_none() {
                    existing_cwd = Some(snap.cwd.clone());
                }
                if existing_output_lines.is_empty() {
                    existing_output_lines = split_lines_capped(&snap.stdout, &snap.stderr);
                }
            }
        }

        if let (Some(sid), Some(reg)) = (&browser_session_id, &browser_sessions) {
            if browser_url.is_none() {
                if let Some(sess) = reg.get_session(sid) {
                    if let Some((host, tab_id)) = sess.backend().cef_surface_target() {
                        if let Some(tab) = host.tab(tab_id) {
                            if !tab.url.is_empty() {
                                browser_url = Some(tab.url);
                            }
                        }
                    }
                }
            }
        }

        let targets_summary = req
            .targets
            .iter()
            .map(WatchTarget::summary)
            .collect::<Vec<_>>()
            .join(" | ");
        let title = if !req.title.trim().is_empty() {
            req.title.trim().to_owned()
        } else if let Some(ref cmd) = command {
            derive_command_title(cmd)
        } else {
            truncate_str(&targets_summary, 48)
        };

        let now_ms = Utc::now().timestamp_millis();
        let initial_note = match kind {
            WatchTaskKind::Terminal => "监听终端任务，完成后自动唤醒...".to_owned(),
            WatchTaskKind::Browser => "监听页面变化与健康状态，完成或异常时自动唤醒...".to_owned(),
            WatchTaskKind::File => "监听文件变化，满足条件后自动唤醒...".to_owned(),
            WatchTaskKind::Http => "监听接口就绪状态，就绪后自动唤醒...".to_owned(),
            WatchTaskKind::Timer => format!("定时等待 {timeout_secs}s，到期自动唤醒..."),
            WatchTaskKind::Composite => "监听多项任务条件，任意满足即自动唤醒...".to_owned(),
        };

        let task = BackgroundWatchTask {
            watch_id: watch_id.clone(),
            chat_id: req.chat_id,
            bot_id: req.bot_id,
            bound_agent_id: req.bound_agent_id,
            session_id: req.session_id,
            title: title.clone(),
            kind,
            status: WatchTaskStatus::Watching,
            command,
            cwd: existing_cwd,
            process_id: process_id_opt.clone(),
            browser_session_id,
            browser_url,
            resume_goal: req.resume_goal.clone(),
            target_summary: targets_summary.clone(),
            auto_wake: true,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            timeout_secs,
            exit_code: None,
            output_lines: existing_output_lines,
            last_status_note: initial_note,
            wakeup_reason: None,
            wakeup_summary: None,
        };

        let (ctrl_tx, ctrl_rx) = oneshot::channel::<ControlSignal>();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "WatchRuntime mutex poisoned".to_owned())?;
            Self::insert_task_locked(&mut guard, task.clone());
            if let Some(ref pid) = process_id_opt {
                guard.process_to_watch.insert(pid.clone(), watch_id.clone());
            }
            guard.handles.insert(
                watch_id.clone(),
                ActiveWatchHandle {
                    control_tx: Some(ctrl_tx),
                    processes: Some(Arc::clone(&processes)),
                    process_id: process_id_opt,
                },
            );
        }
        let _ = self
            .event_tx
            .send(WatchRuntimeEvent::TaskUpdated(task.clone()));

        let rt = Arc::clone(self);
        let wid = watch_id.clone();
        let targets = req.targets;
        tokio::spawn(async move {
            rt.run_watch_loop(
                wid,
                targets,
                timeout_secs,
                ctrl_rx,
                Some(processes),
                browser_sessions,
                http_client,
            )
            .await;
        });

        let user_message = format!(
            "已进入后台智能监听：**{}**\n- 监听条件：`{}`\n- 超时保护：{}s\n- 唤醒后继续：{}\n\n完成后（或检测到异常/卡死时）会自动唤醒继续执行，无需手动回复「继续」。",
            title, targets_summary, timeout_secs, req.resume_goal
        );
        let suspend_spec = TurnSuspendSpec {
            watch_id,
            label: title,
            resume_goal: req.resume_goal,
            targets_summary,
            timeout_secs,
            user_message,
        };
        Ok((task, suspend_spec))
    }

    /// Manually wakes a sleeping/watching task right now with its latest observed state.
    pub fn wake_now(&self, watch_id: &str) -> Result<bool, String> {
        let ctrl_tx = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "WatchRuntime mutex poisoned".to_owned())?;
            if let Some(task) = guard.tasks.get_mut(watch_id) {
                task.auto_wake = true;
            } else {
                return Err(format!("Watch task '{watch_id}' not found"));
            }
            guard
                .handles
                .get_mut(watch_id)
                .and_then(|h| h.control_tx.take())
        };
        if let Some(tx) = ctrl_tx {
            let _ = tx.send(ControlSignal::ManualWake);
            return Ok(true);
        }
        // Task already finished; synthesize an immediate manual wakeup from stored task state.
        let task_opt = self.get_task(watch_id);
        if let Some(task) = task_opt {
            let elapsed_ms = (Utc::now().timestamp_millis() - task.started_at_ms).max(0) as u64;
            let ev = WakeupEvent {
                watch_id: task.watch_id.clone(),
                chat_id: task.chat_id,
                bot_id: task.bot_id,
                bound_agent_id: task.bound_agent_id.clone(),
                session_id: task.session_id.clone(),
                title: task.title.clone(),
                kind: task.kind,
                reason: WakeupReason::ManualWake,
                resume_goal: task.resume_goal.clone(),
                summary: format!("Manually woken by user (status={})", task.status.as_str()),
                payload: json!({"status": task.status.as_str(), "exit_code": task.exit_code, "browser_url": task.browser_url, "output_tail": tail_lines(&task.output_lines, 40), }),
                elapsed_ms,
                suggested_next_action: None,
                browser_session_id: task.browser_session_id.clone(),
                process_id: task.process_id.clone(),
            };
            let _ = self.event_tx.send(WatchRuntimeEvent::TaskWoken(ev));
            return Ok(true);
        }
        Ok(false)
    }

    /// Cancels an active watch task (and optionally kills its underlying background process).
    pub async fn cancel_watch(&self, watch_id: &str, kill_process: bool) -> Result<bool, String> {
        let (handle, updated_task) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "WatchRuntime mutex poisoned".to_owned())?;
            let handle = guard.handles.remove(watch_id);
            let updated = if let Some(task) = guard.tasks.get_mut(watch_id) {
                task.status = WatchTaskStatus::Cancelled;
                task.auto_wake = false;
                task.finished_at_ms = Some(Utc::now().timestamp_millis());
                task.updated_at_ms = Utc::now().timestamp_millis();
                task.last_status_note = "已取消".to_owned();
                Some(task.clone())
            } else {
                None
            };
            (handle, updated)
        };
        let existed = handle.is_some() || updated_task.is_some();
        if let Some(mut h) = handle {
            if let Some(tx) = h.control_tx.take() {
                let _ = tx.send(ControlSignal::Cancel);
            }
            if kill_process {
                if let (Some(procs), Some(pid)) = (h.processes, h.process_id) {
                    if let Err(err) = procs.kill(&pid).await {
                        tracing::warn!(
                            watch_id = %watch_id,
                            process_id = %pid,
                            error = %err,
                            "WatchRuntime failed to kill background process during cancel_watch"
                        );
                    }
                }
            }
        }
        if let Some(task) = updated_task {
            if self.event_tx.send(WatchRuntimeEvent::TaskUpdated(task)).is_err() {
                tracing::debug!(watch_id = %watch_id, "WatchRuntime TaskUpdated dropped: no subscribers");
            }
            if self
                .event_tx
                .send(WatchRuntimeEvent::TaskCancelled {
                    watch_id: watch_id.to_owned(),
                })
                .is_err()
            {
                tracing::debug!(watch_id = %watch_id, "WatchRuntime TaskCancelled dropped: no subscribers");
            }
        }
        Ok(existed)
    }

    fn cancel_active_matching_locked(
        &self,
        predicate: impl Fn(&BackgroundWatchTask) -> bool,
    ) -> (Vec<String>, Vec<(Arc<ProcessRegistry>, String)>) {
        let now_ms = Utc::now().timestamp_millis();
        let mut cancelled_ids = Vec::new();
        let mut updated_tasks = Vec::new();
        let mut handles_to_cancel = Vec::new();
        let mut procs_to_kill = Vec::new();

        if let Ok(mut guard) = self.inner.lock() {
            let matching_ids: Vec<String> = guard
                .tasks
                .values()
                .filter(|t| t.is_active() && predicate(t))
                .map(|t| t.watch_id.clone())
                .collect();
            for wid in matching_ids {
                if let Some(h) = guard.handles.remove(&wid) {
                    handles_to_cancel.push(h);
                }
                if let Some(task) = guard.tasks.get_mut(&wid) {
                    task.status = WatchTaskStatus::Cancelled;
                    task.auto_wake = false;
                    task.finished_at_ms = Some(now_ms);
                    task.updated_at_ms = now_ms;
                    task.last_status_note = "已取消".to_owned();
                    updated_tasks.push(task.clone());
                }
                cancelled_ids.push(wid);
            }
        }

        for mut h in handles_to_cancel {
            if let Some(tx) = h.control_tx.take() {
                let _ = tx.send(ControlSignal::Cancel);
            }
            if let (Some(procs), Some(pid)) = (h.processes, h.process_id) {
                procs_to_kill.push((procs, pid));
            }
        }

        for task in updated_tasks {
            let wid = task.watch_id.clone();
            let _ = self.event_tx.send(WatchRuntimeEvent::TaskUpdated(task));
            let _ = self
                .event_tx
                .send(WatchRuntimeEvent::TaskCancelled { watch_id: wid });
        }

        (cancelled_ids, procs_to_kill)
    }

    /// Cancels all active watches owned by `chat_id` (optionally killing background processes)
    /// and returns the cancelled watch IDs.
    pub async fn cancel_watches_for_chat(&self, chat_id: i64, kill_process: bool) -> Vec<String> {
        let (cancelled_ids, procs_to_kill) =
            self.cancel_active_matching_locked(|t| t.chat_id == Some(chat_id));
        if kill_process {
            for (procs, pid) in procs_to_kill {
                let _ = procs.kill(&pid).await;
            }
        }
        cancelled_ids
    }

    /// Cancels all active watches owned by `session_id` (optionally killing background processes)
    /// and returns the cancelled watch IDs.
    pub async fn cancel_watches_for_session(
        &self,
        session_id: &str,
        kill_process: bool,
    ) -> Vec<String> {
        let sid = session_id.trim();
        let (cancelled_ids, procs_to_kill) =
            self.cancel_active_matching_locked(|t| t.session_id == sid);
        if kill_process {
            for (procs, pid) in procs_to_kill {
                let _ = procs.kill(&pid).await;
            }
        }
        cancelled_ids
    }

    /// Synchronously cancels all active watch observer loops (used on logout/shutdown) and returns
    /// the cancelled watch IDs.
    pub fn cancel_all_watches_sync(&self) -> Vec<String> {
        let (cancelled_ids, _) = self.cancel_active_matching_locked(|_| true);
        cancelled_ids
    }

    /// Cancels all active watch tasks (optionally killing background processes) and returns their IDs.
    pub async fn cancel_all_watches(&self, kill_process: bool) -> Vec<String> {
        let (cancelled_ids, procs_to_kill) = self.cancel_active_matching_locked(|_| true);
        if kill_process {
            for (procs, pid) in procs_to_kill {
                let _ = procs.kill(&pid).await;
            }
        }
        cancelled_ids
    }

    fn insert_task_locked(guard: &mut RuntimeInner, task: BackgroundWatchTask) {
        let id = task.watch_id.clone();
        if !guard.tasks.contains_key(&id) {
            guard.order.push_back(id.clone());
        }
        guard.tasks.insert(id, task);
        while guard.order.len() > MAX_RETAINED_TASKS {
            if let Some(oldest_pos) = guard
                .order
                .iter()
                .position(|wid| guard.tasks.get(wid).is_none_or(|t| !t.is_active()))
            {
                if let Some(oldest_id) = guard.order.remove(oldest_pos) {
                    if let Some(removed) = guard.tasks.remove(&oldest_id) {
                        if let Some(pid) = removed.process_id {
                            if guard.process_to_watch.get(&pid).map(String::as_str)
                                == Some(oldest_id.as_str())
                            {
                                guard.process_to_watch.remove(&pid);
                            }
                        }
                    }
                }
            } else {
                break;
            }
        }
    }

    fn append_output_lines(&self, watch_id: &str, lines: Vec<String>, status_note: Option<String>) {
        if lines.is_empty() && status_note.is_none() {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(task) = guard.tasks.get_mut(watch_id) {
                task.updated_at_ms = now_ms;
                if let Some(ref note) = status_note {
                    task.last_status_note = note.clone();
                }
                if !lines.is_empty() {
                    task.output_lines.extend(lines.iter().cloned());
                    if task.output_lines.len() > MAX_OUTPUT_LINES_PER_TASK {
                        let excess = task.output_lines.len() - MAX_OUTPUT_LINES_PER_TASK;
                        task.output_lines.drain(0..excess);
                    }
                }
            } else {
                return;
            }
        }
        let _ = self.event_tx.send(WatchRuntimeEvent::TaskOutputAppended {
            watch_id: watch_id.to_owned(),
            new_lines: lines,
            status_note,
            updated_at_ms: now_ms,
        });
    }

    fn update_browser_url(&self, watch_id: &str, url: &str) {
        if url.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(task) = guard.tasks.get_mut(watch_id) {
                if task.browser_url.as_deref() != Some(url) {
                    task.browser_url = Some(url.to_owned());
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_watch_loop(
        self: Arc<Self>,
        watch_id: String,
        targets: Vec<WatchTarget>,
        timeout_secs: u64,
        ctrl_rx: oneshot::Receiver<ControlSignal>,
        processes: Option<Arc<ProcessRegistry>>,
        browser_sessions: Option<Arc<BrowserSessionRegistry>>,
        http_client: Option<reqwest::Client>,
    ) {
        let started = Instant::now();
        let (fire_tx, mut fire_rx) = tokio::sync::mpsc::channel::<TargetTrigger>(4);
        let mut child_tasks = Vec::with_capacity(targets.len());

        for target in targets {
            let rt = Arc::clone(&self);
            let wid = watch_id.clone();
            let tx = fire_tx.clone();
            let procs = processes.clone();
            let browsers = browser_sessions.clone();
            let http = http_client.clone();
            let handle = tokio::spawn(async move {
                match target {
                    WatchTarget::TerminalProcess {
                        process_id,
                        command,
                        wake_on_exit,
                        stdout_pattern,
                        stderr_pattern,
                        stall_timeout_secs,
                    } => {
                        observe_terminal_target(
                            rt,
                            wid,
                            tx,
                            procs,
                            process_id,
                            command,
                            wake_on_exit,
                            stdout_pattern,
                            stderr_pattern,
                            stall_timeout_secs,
                        )
                        .await;
                    }
                    WatchTarget::BrowserTab {
                        session_id,
                        selector_present,
                        selector_gone,
                        text_contains,
                        text_absent,
                        text_stable_secs,
                        url_contains,
                        url_changed_from,
                        js_condition,
                        wake_on_anomaly,
                        stall_timeout_secs,
                        poll_interval_ms,
                        ..
                    } => {
                        observe_browser_target(
                            rt,
                            wid,
                            tx,
                            browsers,
                            session_id,
                            selector_present,
                            selector_gone,
                            text_contains,
                            text_absent,
                            text_stable_secs,
                            url_contains,
                            url_changed_from,
                            js_condition,
                            wake_on_anomaly,
                            stall_timeout_secs,
                            poll_interval_ms,
                        )
                        .await;
                    }
                    WatchTarget::FilePath { path, condition } => {
                        observe_file_target(rt, wid, tx, path, condition).await;
                    }
                    WatchTarget::HttpEndpoint {
                        url,
                        expect_status,
                        body_contains,
                        wake_on_error,
                        poll_interval_ms,
                    } => {
                        observe_http_target(
                            rt,
                            wid,
                            tx,
                            http,
                            url,
                            expect_status,
                            body_contains,
                            wake_on_error,
                            poll_interval_ms,
                        )
                        .await;
                    }
                    WatchTarget::Timer { delay_secs } => {
                        let d = Duration::from_secs(delay_secs.max(1));
                        tokio::time::sleep(d).await;
                        let _ = tx
                            .send(TargetTrigger {
                                reason: WakeupReason::TimerElapsed,
                                summary: format!("Timer elapsed after {delay_secs}s"),
                                payload: json!({ "delay_secs": delay_secs }),
                                exit_code: None,
                                suggested_next_action: None,
                            })
                            .await;
                    }
                }
            });
            child_tasks.push(handle);
        }
        drop(fire_tx);

        let timeout_dur = Duration::from_secs(timeout_secs.max(5));
        let trigger: Option<TargetTrigger> = tokio::select! {
            ctrl = ctrl_rx => {
                match ctrl {
                    Ok(ControlSignal::ManualWake) => {
                        let tail = self.get_task(&watch_id).map(|t| tail_lines(&t.output_lines, 40)).unwrap_or_default();
                        Some(TargetTrigger {
                            reason: WakeupReason::ManualWake,
                            summary: "Manually woken by user".to_owned(),
                            payload: json!({ "output_tail": tail }),
                            exit_code: None,
                            suggested_next_action: None,
                        })
                    }
                    Ok(ControlSignal::Cancel) | Err(_) => None,
                }
            }
            maybe_trig = fire_rx.recv() => maybe_trig,
            _ = tokio::time::sleep(timeout_dur) => {
                let tail = self.get_task(&watch_id).map(|t| tail_lines(&t.output_lines, 40)).unwrap_or_default();
                Some(TargetTrigger {
                    reason: WakeupReason::TimedOut,
                    summary: format!("Watch timed out after {timeout_secs}s without matching trigger"),
                    payload: json!({ "timeout_secs": timeout_secs, "output_tail": tail }),
                    exit_code: None,
                    suggested_next_action: Some("Inspect current output/page state and either recover or re-watch".to_owned()),
                })
            }
        };

        for h in child_tasks {
            h.abort();
        }

        let Some(trig) = trigger else {
            // Cancelled cleanly.
            return;
        };

        let elapsed_ms = started.elapsed().as_millis() as u64;
        let (updated_task, should_wake) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            guard.handles.remove(&watch_id);
            let Some(task) = guard.tasks.get_mut(&watch_id) else {
                return;
            };
            if task.status == WatchTaskStatus::Cancelled {
                return;
            }
            let now_ms = Utc::now().timestamp_millis();
            task.updated_at_ms = now_ms;
            task.finished_at_ms = Some(now_ms);
            if let Some(code) = trig.exit_code {
                task.exit_code = Some(code);
            }
            task.wakeup_reason = Some(trig.reason);
            task.wakeup_summary = Some(trig.summary.clone());
            task.status = match trig.reason {
                WakeupReason::BrowserAnomaly | WakeupReason::Stalled => {
                    WatchTaskStatus::AnomalyDetected
                }
                WakeupReason::TimedOut => WatchTaskStatus::TimedOut,
                _ => WatchTaskStatus::Completed,
            };
            task.last_status_note = truncate_str(&trig.summary, 96);
            (task.clone(), task.auto_wake)
        };

        let _ = self
            .event_tx
            .send(WatchRuntimeEvent::TaskUpdated(updated_task.clone()));

        if should_wake {
            let wakeup = WakeupEvent {
                watch_id: updated_task.watch_id.clone(),
                chat_id: updated_task.chat_id,
                bot_id: updated_task.bot_id,
                bound_agent_id: updated_task.bound_agent_id.clone(),
                session_id: updated_task.session_id.clone(),
                title: updated_task.title.clone(),
                kind: updated_task.kind,
                reason: trig.reason,
                resume_goal: updated_task.resume_goal.clone(),
                summary: trig.summary,
                payload: trig.payload,
                elapsed_ms,
                suggested_next_action: trig.suggested_next_action,
                browser_session_id: updated_task.browser_session_id.clone(),
                process_id: updated_task.process_id.clone(),
            };
            let _ = self.event_tx.send(WatchRuntimeEvent::TaskWoken(wakeup));
        }
    }
}

struct TargetTrigger {
    reason: WakeupReason,
    summary: String,
    payload: Value,
    exit_code: Option<i32>,
    suggested_next_action: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn observe_terminal_target(
    rt: Arc<WatchRuntime>,
    watch_id: String,
    fire_tx: tokio::sync::mpsc::Sender<TargetTrigger>,
    processes: Option<Arc<ProcessRegistry>>,
    process_id: String,
    command: String,
    wake_on_exit: bool,
    stdout_pattern: Option<String>,
    stderr_pattern: Option<String>,
    stall_timeout_secs: Option<u64>,
) {
    let Some(procs) = processes else {
        let _ = fire_tx
            .send(TargetTrigger {
                reason: WakeupReason::Stalled,
                summary: "ProcessRegistry unavailable for terminal watch".to_owned(),
                payload: json!({ "process_id": process_id }),
                exit_code: None,
                suggested_next_action: None,
            })
            .await;
        return;
    };

    // Subscribe BEFORE checking current snapshot so we never miss a fast exit race.
    let mut rx = match procs.subscribe(&process_id) {
        Ok(rx) => rx,
        Err(err) => {
            let _ = fire_tx
                .send(TargetTrigger {
                    reason: WakeupReason::ProcessExited,
                    summary: format!("Process '{process_id}' unavailable: {err}"),
                    payload: json!({ "process_id": process_id, "error": err }),
                    exit_code: None,
                    suggested_next_action: None,
                })
                .await;
            return;
        }
    };

    // Check if already exited or already matched pattern in existing buffer.
    if let Ok(snap) = procs.snapshot_full(&process_id) {
        if let Some(ref pat) = stdout_pattern {
            if !pat.is_empty() && snap.stdout.contains(pat) {
                let _ = fire_tx
                    .send(TargetTrigger {
                        reason: WakeupReason::OutputMatched,
                        summary: format!("Process '{process_id}' stdout matched '{pat}'"),
                        payload: json!({"process_id": process_id, "command": snap.command, "matched_pattern": pat, "running": snap.running, "exit_code": snap.exit_code, "stdout_tail": tail_chars(&snap.stdout, 3000), "stderr_tail": tail_chars(&snap.stderr, 1500), }),
                        exit_code: snap.exit_code,
                        suggested_next_action: None,
                    })
                    .await;
                return;
            }
        }
        if let Some(ref pat) = stderr_pattern {
            if !pat.is_empty() && snap.stderr.contains(pat) {
                let _ = fire_tx
                    .send(TargetTrigger {
                        reason: WakeupReason::OutputMatched,
                        summary: format!("Process '{process_id}' stderr matched '{pat}'"),
                        payload: json!({"process_id": process_id, "command": snap.command, "matched_pattern": pat, "running": snap.running, "exit_code": snap.exit_code, "stdout_tail": tail_chars(&snap.stdout, 2000), "stderr_tail": tail_chars(&snap.stderr, 2000), }),
                        exit_code: snap.exit_code,
                        suggested_next_action: None,
                    })
                    .await;
                return;
            }
        }
        if !snap.running && wake_on_exit {
            let _ = fire_tx
                .send(TargetTrigger {
                    reason: WakeupReason::ProcessExited,
                    summary: format!(
                        "Process '{}' exited with code {:?}",
                        process_id, snap.exit_code
                    ),
                    payload: json!({"process_id": process_id, "command": snap.command, "exit_code": snap.exit_code, "stdout_tail": tail_chars(&snap.stdout, 3500), "stderr_tail": tail_chars(&snap.stderr, 2000), }),
                    exit_code: snap.exit_code,
                    suggested_next_action: None,
                })
                .await;
            return;
        }
    }

    let mut last_activity = Instant::now();
    let stall_limit = stall_timeout_secs.map(|s| Duration::from_secs(s.max(5)));
    let mut pending_lines: Vec<String> = Vec::new();

    loop {
        let timer_dur: Option<Duration> = if !pending_lines.is_empty() {
            Some(Duration::from_millis(160))
        } else {
            stall_limit.map(|limit| limit.saturating_sub(last_activity.elapsed()))
        };
        let timer_fut = async {
            match timer_dur {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(ProcessEvent::StdoutChunk { chunk, .. }) => {
                        last_activity = Instant::now();
                        for line in chunk.lines() {
                            pending_lines.push(line.to_owned());
                        }
                        if let Some(ref pat) = stdout_pattern {
                            if !pat.is_empty() && chunk.contains(pat) {
                                if !pending_lines.is_empty() {
                                    rt.append_output_lines(&watch_id, std::mem::take(&mut pending_lines), None);
                                }
                                let snap = procs.snapshot_full(&process_id).ok();
                                let _ = fire_tx.send(TargetTrigger {
                                    reason: WakeupReason::OutputMatched,
                                    summary: format!("Process '{process_id}' stdout matched '{pat}'"),
                                    payload: json!({"process_id": process_id, "command": command, "matched_pattern": pat, "running": snap.as_ref().map(|s| s.running).unwrap_or(true), "exit_code": snap.as_ref().and_then(|s| s.exit_code), "stdout_tail": snap.as_ref().map(|s| tail_chars(&s.stdout, 3000)).unwrap_or_else(|| chunk.clone()), "stderr_tail": snap.as_ref().map(|s| tail_chars(&s.stderr, 1500)).unwrap_or_default(), }),
                                    exit_code: snap.and_then(|s| s.exit_code),
                                    suggested_next_action: None,
                                }).await;
                                return;
                            }
                        }
                    }
                    Ok(ProcessEvent::StderrChunk { chunk, .. }) => {
                        last_activity = Instant::now();
                        for line in chunk.lines() {
                            pending_lines.push(format!("[stderr] {line}"));
                        }
                        if let Some(ref pat) = stderr_pattern {
                            if !pat.is_empty() && chunk.contains(pat) {
                                if !pending_lines.is_empty() {
                                    rt.append_output_lines(&watch_id, std::mem::take(&mut pending_lines), None);
                                }
                                let snap = procs.snapshot_full(&process_id).ok();
                                let _ = fire_tx.send(TargetTrigger {
                                    reason: WakeupReason::OutputMatched,
                                    summary: format!("Process '{process_id}' stderr matched '{pat}'"),
                                    payload: json!({"process_id": process_id, "command": command, "matched_pattern": pat, "running": snap.as_ref().map(|s| s.running).unwrap_or(true), "exit_code": snap.as_ref().and_then(|s| s.exit_code), "stdout_tail": snap.as_ref().map(|s| tail_chars(&s.stdout, 2000)).unwrap_or_default(), "stderr_tail": snap.as_ref().map(|s| tail_chars(&s.stderr, 2000)).unwrap_or_else(|| chunk.clone()), }),
                                    exit_code: snap.and_then(|s| s.exit_code),
                                    suggested_next_action: None,
                                }).await;
                                return;
                            }
                        }
                    }
                    Ok(ProcessEvent::Exited { exit_code, stdout_tail, stderr_tail, .. }) => {
                        if !pending_lines.is_empty() {
                            rt.append_output_lines(&watch_id, std::mem::take(&mut pending_lines), None);
                        }
                        if wake_on_exit {
                            let status_txt = match exit_code {
                                Some(0) => format!("命令执行成功 (exit 0): {}", truncate_str(&command, 64)),
                                Some(code) => format!("命令退出 (exit {code}): {}", truncate_str(&command, 64)),
                                None => format!("命令已终止: {}", truncate_str(&command, 64)),
                            };
                            let _ = fire_tx.send(TargetTrigger {
                                reason: WakeupReason::ProcessExited,
                                summary: status_txt,
                                payload: json!({"process_id": process_id, "command": command, "exit_code": exit_code, "stdout_tail": stdout_tail, "stderr_tail": stderr_tail, }),
                                exit_code,
                                suggested_next_action: if exit_code.unwrap_or(-1) != 0 {
                                    Some("Analyze the non-zero exit output and fix or report the failure".to_owned())
                                } else {
                                    None
                                },
                            }).await;
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        last_activity = Instant::now();
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        if !pending_lines.is_empty() {
                            rt.append_output_lines(&watch_id, std::mem::take(&mut pending_lines), None);
                        }
                        let snap = procs.snapshot_full(&process_id).ok();
                        let exit_code = snap.as_ref().and_then(|s| s.exit_code);
                        let _ = fire_tx.send(TargetTrigger {
                            reason: WakeupReason::ProcessExited,
                            summary: format!("Process '{process_id}' finished (exit_code={exit_code:?})"),
                            payload: json!({"process_id": process_id, "command": command, "exit_code": exit_code, "stdout_tail": snap.as_ref().map(|s| tail_chars(&s.stdout, 3500)).unwrap_or_default(), "stderr_tail": snap.as_ref().map(|s| tail_chars(&s.stderr, 2000)).unwrap_or_default(), }),
                            exit_code,
                            suggested_next_action: None,
                        }).await;
                        return;
                    }
                }
            }
            _ = timer_fut => {
                if !pending_lines.is_empty() {
                    let note = pending_lines.last().map(|l| truncate_str(l.trim(), 80));
                    rt.append_output_lines(&watch_id, std::mem::take(&mut pending_lines), note);
                }
                if let Some(limit) = stall_limit {
                    if last_activity.elapsed() >= limit {
                        let snap = procs.snapshot_full(&process_id).ok();
                        let _ = fire_tx.send(TargetTrigger {
                            reason: WakeupReason::Stalled,
                            summary: format!(
                                "Process '{process_id}' produced no output for {}s",
                                limit.as_secs()
                            ),
                            payload: json!({"process_id": process_id, "command": command, "stalled_secs": limit.as_secs(), "running": snap.as_ref().map(|s| s.running).unwrap_or(true), "stdout_tail": snap.as_ref().map(|s| tail_chars(&s.stdout, 2000)).unwrap_or_default(), "stderr_tail": snap.as_ref().map(|s| tail_chars(&s.stderr, 1500)).unwrap_or_default(), }),
                            exit_code: None,
                            suggested_next_action: Some("Check if the process is waiting for stdin (`process_write`), hung (`process_kill`), or legitimately silent".to_owned()),
                        }).await;
                        return;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn observe_browser_target(
    rt: Arc<WatchRuntime>,
    watch_id: String,
    fire_tx: tokio::sync::mpsc::Sender<TargetTrigger>,
    browser_sessions: Option<Arc<BrowserSessionRegistry>>,
    session_id: String,
    selector_present: Option<String>,
    selector_gone: Option<String>,
    text_contains: Option<String>,
    text_absent: Option<String>,
    text_stable_secs: Option<u64>,
    url_contains: Option<String>,
    url_changed_from: Option<String>,
    js_condition: Option<String>,
    wake_on_anomaly: bool,
    stall_timeout_secs: Option<u64>,
    poll_interval_ms: u64,
) {
    let Some(reg) = browser_sessions else {
        let _ = fire_tx
            .send(TargetTrigger {
                reason: WakeupReason::BrowserAnomaly,
                summary: "BrowserSessionRegistry unavailable".to_owned(),
                payload: json!({ "session_id": session_id }),
                exit_code: None,
                suggested_next_action: None,
            })
            .await;
        return;
    };

    let interval = Duration::from_millis(poll_interval_ms.clamp(400, 10_000));
    let started = Instant::now();
    let stall_limit = Duration::from_secs(stall_timeout_secs.unwrap_or(90).max(15));
    let mut last_text_hash: Option<String> = None;
    let mut last_text_len: usize = 0;
    let mut last_change_at = Instant::now();
    let mut last_frame_count: u64 = 0;
    let mut consecutive_probe_errors: u32 = 0;
    let mut unchanged_ticks: u32 = 0;
    let mut ticks: u64 = 0;
    let mut observer_seq: u64 = 0;
    let mut seen_event_seqs = std::collections::HashSet::<u64>::new();
    let mut captured_events: Vec<bot_browser::types::BrowserTransientEvent> = Vec::new();
    let mut latched_text_contains = false;

    loop {
        let Some(sess) = reg.get_session(&session_id) else {
            let _ = fire_tx
                .send(TargetTrigger {
                    reason: WakeupReason::BrowserAnomaly,
                    summary: format!("Browser session '{session_id}' no longer exists"),
                    payload: json!({ "session_id": session_id }),
                    exit_code: None,
                    suggested_next_action: Some(
                        "Re-open the target page with browser_navigate".to_owned(),
                    ),
                })
                .await;
            return;
        };

        // 1. Passive browser health inspection (crashes, load errors, blocking dialogs, hung CEF).
        let health = sess.health_report().await;
        if !health.url.is_empty() {
            rt.update_browser_url(&watch_id, &health.url);
        }
        if wake_on_anomaly && health.state.is_anomaly() {
            let note = format!(
                "[{}s] 检测到浏览器异常 ({}): {}",
                started.elapsed().as_secs(),
                health.state.as_str(),
                health.summary
            );
            rt.append_output_lines(&watch_id, vec![note], Some(health.summary.clone()));
            let _ = fire_tx
                .send(TargetTrigger {
                    reason: WakeupReason::BrowserAnomaly,
                    summary: format!(
                        "Browser anomaly detected ({}): {}",
                        health.state.as_str(),
                        health.summary
                    ),
                    payload: serde_json::to_value(&health).unwrap_or_default(),
                    exit_code: None,
                    suggested_next_action: health.suggested_recovery.map(|r| {
                        format!("Call browser_health with session_id='{session_id}', action='{r}'")
                    }),
                })
                .await;
            return;
        }

        // Respect human takeover so we don't fight user interaction.
        if matches!(
            sess.control_mode(),
            BrowserControlMode::UserTakeover { .. } | BrowserControlMode::WaitingForTakeover { .. }
        ) {
            if ticks % 4 == 0 {
                rt.append_output_lines(
                    &watch_id,
                    vec![format!(
                        "[{}s] 用户接管浏览器中，暂停自动探测...",
                        started.elapsed().as_secs()
                    )],
                    Some("等待用户接管完成...".to_owned()),
                );
            }
            ticks += 1;
            tokio::time::sleep(interval).await;
            continue;
        }

        // 2. Lightweight read-only DOM/URL + transient toast/alert observation.
        match sess
            .passive_observe_page_since(
                selector_present.as_deref(),
                selector_gone.as_deref(),
                text_contains.as_deref(),
                text_absent.as_deref(),
                js_condition.as_deref(),
                observer_seq,
            )
            .await
        {
            Ok(obs) => {
                consecutive_probe_errors = 0;
                observer_seq = observer_seq.max(obs.observer_seq);
                if !obs.url.is_empty() {
                    rt.update_browser_url(&watch_id, &obs.url);
                }

                // Collect newly seen transient toast/alert/network-error events.
                let mut new_alert_toasts: Vec<bot_browser::types::BrowserTransientEvent> =
                    Vec::new();
                for ev in &obs.transient_events {
                    if seen_event_seqs.insert(ev.seq) {
                        captured_events.push(ev.clone());
                        rt.append_output_lines(
                            &watch_id,
                            vec![format!(
                                "[{}s] ⚡ [瞬时消息/{}] {}",
                                started.elapsed().as_secs(),
                                ev.level,
                                truncate_str(&ev.text, 120)
                            )],
                            Some(format!("捕获提示: {}", truncate_str(&ev.text, 64))),
                        );
                        if let Some(ref needle) = text_contains {
                            if ev.text.contains(needle) {
                                latched_text_contains = true;
                            }
                        }
                        if ev.is_error_or_warning() && (ticks > 0 || ev.age_ms <= 8_000) {
                            new_alert_toasts.push(ev.clone());
                        }
                    }
                }
                if obs.text_contains == Some(true) {
                    latched_text_contains = true;
                }

                let text_changed = last_text_hash.as_deref() != Some(obs.text_hash.as_str())
                    || obs.text_len != last_text_len;
                let frame_progressed = health.frame_count > last_frame_count;
                if text_changed || frame_progressed || !new_alert_toasts.is_empty() {
                    unchanged_ticks = 0;
                } else {
                    unchanged_ticks = unchanged_ticks.saturating_add(1);
                }
                if text_changed {
                    let delta = obs.text_len as isize - last_text_len as isize;
                    last_text_hash = Some(obs.text_hash.clone());
                    last_text_len = obs.text_len;
                    last_change_at = Instant::now();
                    let sign = if delta >= 0 { "+" } else { "" };
                    let note = format!("页面更新中 (DOM {} 字符, {sign}{delta})", obs.text_len);
                    rt.append_output_lines(
                        &watch_id,
                        vec![format!(
                            "[{}s] {} | {}",
                            started.elapsed().as_secs(),
                            note,
                            truncate_str(&obs.title, 48)
                        )],
                        Some(note),
                    );
                } else if ticks == 0 || ticks % 10 == 0 {
                    rt.append_output_lines(
                        &watch_id,
                        vec![format!(
                            "[{}s] 监听中 · DOM {} 字符 · frames={} · {}",
                            started.elapsed().as_secs(),
                            obs.text_len,
                            health.frame_count,
                            truncate_str(&obs.url, 60)
                        )],
                        Some(format!("页面监听中 ({} 字符)", obs.text_len)),
                    );
                }
                if frame_progressed {
                    last_frame_count = health.frame_count;
                }

                // Evaluate explicit conditions.
                let mut has_explicit_cond = false;
                let mut all_explicit_met = true;
                let mut matched_desc = Vec::new();

                if let Some(ref sel) = selector_present {
                    has_explicit_cond = true;
                    if obs.selector_present == Some(true) {
                        matched_desc.push(format!("selector_present('{sel}')"));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if let Some(ref sel) = selector_gone {
                    has_explicit_cond = true;
                    if obs.selector_gone == Some(true) {
                        matched_desc.push(format!("selector_gone('{sel}')"));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if let Some(ref needle) = text_contains {
                    has_explicit_cond = true;
                    if latched_text_contains || obs.text_contains == Some(true) {
                        matched_desc.push(format!("text_contains('{needle}')"));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if let Some(ref needle) = text_absent {
                    has_explicit_cond = true;
                    if obs.text_absent == Some(true) {
                        matched_desc.push(format!("text_absent('{needle}')"));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if let Some(ref sub) = url_contains {
                    has_explicit_cond = true;
                    if obs.url.contains(sub) {
                        matched_desc.push(format!("url_contains('{sub}')"));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if let Some(ref orig) = url_changed_from {
                    has_explicit_cond = true;
                    if obs.url != *orig {
                        matched_desc.push(format!("url_changed -> {}", obs.url));
                    } else {
                        all_explicit_met = false;
                    }
                }
                if js_condition.is_some() {
                    has_explicit_cond = true;
                    if obs.js_matched == Some(true) {
                        matched_desc.push("js_condition=true".to_owned());
                    } else {
                        all_explicit_met = false;
                    }
                }

                // Check text stabilization condition (if configured).
                let stable_ok = match text_stable_secs {
                    Some(req_secs) => {
                        obs.text_len > 0
                            && last_change_at.elapsed() >= Duration::from_secs(req_secs.max(1))
                    }
                    None => true,
                };

                let triggered = if text_stable_secs.is_some() {
                    stable_ok && (!has_explicit_cond || all_explicit_met)
                } else {
                    has_explicit_cond && all_explicit_met
                };

                if triggered {
                    let reason = if text_stable_secs.is_some() && !has_explicit_cond {
                        WakeupReason::BrowserTextStabilized
                    } else {
                        WakeupReason::BrowserConditionMet
                    };
                    if let Some(s) = text_stable_secs {
                        matched_desc.push(format!("text_stable({s}s)"));
                    }
                    let summary = format!(
                        "Browser condition met ({}) on {}",
                        matched_desc.join(" & "),
                        truncate_str(&obs.url, 64)
                    );
                    rt.append_output_lines(
                        &watch_id,
                        vec![format!(
                            "[{}s] 触发唤醒: {summary}",
                            started.elapsed().as_secs()
                        )],
                        Some(summary.clone()),
                    );
                    let _ = fire_tx
                        .send(TargetTrigger {
                            reason,
                            summary,
                            payload: json!({"session_id": session_id, "url": obs.url, "title": obs.title, "ready_state": obs.ready_state, "text_len": obs.text_len, "text_tail": obs.text_tail, "matched": matched_desc, "health_state": health.state.as_str(), "transient_events": captured_events, "inline_errors": obs.inline_errors, }),
                            exit_code: None,
                            suggested_next_action: None,
                        })
                        .await;
                    return;
                }

                // If a transient error/warning toast or validation alert appeared while waiting,
                // wake IMMEDIATELY instead of hanging until timeout!
                if wake_on_anomaly && !new_alert_toasts.is_empty() {
                    let alert_text = new_alert_toasts
                        .iter()
                        .map(|e| e.text.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    let summary = format!(
                        "Transient alert/toast detected on {}: {}",
                        truncate_str(&obs.url, 64),
                        truncate_str(&alert_text, 180)
                    );
                    rt.append_output_lines(
                        &watch_id,
                        vec![format!(
                            "[{}s] ⚡ 瞬时提示唤醒: {summary}",
                            started.elapsed().as_secs()
                        )],
                        Some(format!("捕获提示: {}", truncate_str(&alert_text, 64))),
                    );
                    let _ = fire_tx
                        .send(TargetTrigger {
                            reason: WakeupReason::BrowserConditionMet,
                            summary,
                            payload: json!({"session_id": session_id, "url": obs.url, "title": obs.title, "ready_state": obs.ready_state, "text_len": obs.text_len, "text_tail": obs.text_tail, "transient_events": captured_events, "inline_errors": obs.inline_errors, "health_state": health.state.as_str(), }),
                            exit_code: None,
                            suggested_next_action: Some(
                                "Read the captured transient alert/toast message and handle it directly; do NOT blindly retry the same action or re-enter sleep_and_watch."
                                    .to_owned(),
                            ),
                        })
                        .await;
                    return;
                }

                // Detect frozen/stalled page (e.g. Gemini stuck showing "停止回答" with zero DOM
                // growth and zero frame updates for `stall_limit`).
                if wake_on_anomaly
                    && last_change_at.elapsed() >= stall_limit
                    && !frame_progressed
                    && (health.loading || has_explicit_cond)
                {
                    let summary = format!(
                        "Browser page appears stalled/frozen on {} (no DOM text or frame changes for {}s)",
                        truncate_str(&obs.url, 64),
                        stall_limit.as_secs()
                    );
                    rt.append_output_lines(
                        &watch_id,
                        vec![format!(
                            "[{}s] 疑似卡死告警: {summary}",
                            started.elapsed().as_secs()
                        )],
                        Some("疑似页面卡死，正在唤醒 AI 诊断...".to_owned()),
                    );
                    let _ = fire_tx
                        .send(TargetTrigger {
                            reason: WakeupReason::BrowserAnomaly,
                            summary,
                            payload: json!({"session_id": session_id, "url": obs.url, "title": obs.title, "text_len": obs.text_len, "text_tail": obs.text_tail, "stalled_secs": stall_limit.as_secs(), "health": health, }),
                            exit_code: None,
                            suggested_next_action: Some(format!(
                                "Inspect the frozen tab via browser_health(session_id='{session_id}', action='inspect') or recover with action='reload' / 'restart_engine'"
                            )),
                        })
                        .await;
                    return;
                }
            }
            Err(err) => {
                consecutive_probe_errors = consecutive_probe_errors.saturating_add(1);
                rt.append_output_lines(
                    &watch_id,
                    vec![format!(
                        "[{}s] 页面探测失败 ({consecutive_probe_errors}/3): {err}",
                        started.elapsed().as_secs()
                    )],
                    Some(format!("探测错误: {}", truncate_str(&err.to_string(), 64))),
                );
                if wake_on_anomaly && consecutive_probe_errors >= 3 {
                    let post_health = sess.health_report().await;
                    let summary = format!(
                        "Browser unresponsive after {consecutive_probe_errors} consecutive probe failures: {err}"
                    );
                    let _ = fire_tx
                        .send(TargetTrigger {
                            reason: WakeupReason::BrowserAnomaly,
                            summary,
                            payload: json!({
                                "session_id": session_id,
                                "error": err.to_string(),
                                "health": post_health,
                            }),
                            exit_code: None,
                            suggested_next_action: Some(format!(
                                "Call browser_health(session_id='{session_id}', action='{}')",
                                if post_health.state == BrowserHealthState::EngineHung
                                    || post_health.state == BrowserHealthState::EngineDisconnected
                                {
                                    "restart_engine"
                                } else {
                                    "reload"
                                }
                            )),
                        })
                        .await;
                    return;
                }
            }
        }

        ticks += 1;
        // Exponential poll backoff up to 30s when DOM & frames are static, snapping back to
        // `interval` immediately on any page update while respecting stabilization/stall deadlines.
        let mut sleep_dur = exponential_poll_backoff(interval, unchanged_ticks, Duration::from_secs(30));
        if let Some(req_secs) = text_stable_secs {
            if last_text_len > 0 {
                let remaining = Duration::from_secs(req_secs.max(1))
                    .saturating_sub(last_change_at.elapsed());
                if !remaining.is_zero() {
                    sleep_dur = sleep_dur.min(remaining.max(interval));
                }
            }
        }
        if wake_on_anomaly {
            let remaining_stall = stall_limit.saturating_sub(last_change_at.elapsed());
            if !remaining_stall.is_zero() {
                sleep_dur = sleep_dur.min(remaining_stall.max(interval));
            }
        }
        tokio::time::sleep(sleep_dur).await;
    }
}

fn exponential_poll_backoff(base: Duration, unchanged_ticks: u32, max_cap: Duration) -> Duration {
    let cap = max_cap.max(base);
    if unchanged_ticks < 2 {
        return base;
    }
    let shift = unchanged_ticks.saturating_sub(1).min(6);
    let mult = 1u32.checked_shl(shift).unwrap_or(64);
    base.saturating_mul(mult).min(cap)
}

async fn observe_file_target(
    rt: Arc<WatchRuntime>,
    watch_id: String,
    fire_tx: tokio::sync::mpsc::Sender<TargetTrigger>,
    path_str: String,
    condition: FileWatchCondition,
) {
    let path = PathBuf::from(&path_str);
    let initial_meta = tokio::fs::metadata(&path).await.ok();
    let initial_mtime = initial_meta.as_ref().and_then(|m| m.modified().ok());
    let initial_size = initial_meta.as_ref().map(|m| m.len());
    let mut last_size = initial_size;
    let mut last_size_change = Instant::now();
    let mut last_read_sig: Option<(u64, Option<std::time::SystemTime>)> = None;

    let watch_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut fs_watch = fabushi_harness::scheduler::watch_single_path(
        format!("watch_{watch_id}"),
        watch_dir,
        false,
    )
    .ok();

    loop {
        match tokio::fs::metadata(&path).await {
            Ok(meta) => {
                let cur_size = meta.len();
                let cur_mtime = meta.modified().ok();
                match &condition {
                    FileWatchCondition::Exists => {
                        let summary = format!("File exists: {path_str} ({cur_size} bytes)");
                        rt.append_output_lines(
                            &watch_id,
                            vec![summary.clone()],
                            Some(summary.clone()),
                        );
                        let _ = fire_tx
                            .send(TargetTrigger {
                                reason: WakeupReason::FileChanged,
                                summary,
                                payload: json!({ "path": path_str, "size_bytes": cur_size }),
                                exit_code: None,
                                suggested_next_action: None,
                            })
                            .await;
                        return;
                    }
                    FileWatchCondition::Modified => {
                        if cur_mtime != initial_mtime || Some(cur_size) != initial_size {
                            let summary = format!("File modified: {path_str} ({cur_size} bytes)");
                            rt.append_output_lines(
                                &watch_id,
                                vec![summary.clone()],
                                Some(summary.clone()),
                            );
                            let _ = fire_tx
                                .send(TargetTrigger {
                                    reason: WakeupReason::FileChanged,
                                    summary,
                                    payload: json!({ "path": path_str, "size_bytes": cur_size }),
                                    exit_code: None,
                                    suggested_next_action: None,
                                })
                                .await;
                            return;
                        }
                    }
                    FileWatchCondition::SizeStable { stable_secs } => {
                        if last_size != Some(cur_size) {
                            last_size = Some(cur_size);
                            last_size_change = Instant::now();
                        } else if cur_size > 0
                            && last_size_change.elapsed()
                                >= Duration::from_secs((*stable_secs).max(1))
                        {
                            let summary = format!(
                                "File stabilized: {path_str} ({cur_size} bytes for {stable_secs}s)"
                            );
                            rt.append_output_lines(
                                &watch_id,
                                vec![summary.clone()],
                                Some(summary.clone()),
                            );
                            let _ = fire_tx
                                .send(TargetTrigger {
                                    reason: WakeupReason::FileChanged,
                                    summary,
                                    payload: json!({ "path": path_str, "size_bytes": cur_size }),
                                    exit_code: None,
                                    suggested_next_action: None,
                                })
                                .await;
                            return;
                        }
                    }
                    FileWatchCondition::Contains { needle } => {
                        let sig = (cur_size, cur_mtime);
                        if last_read_sig != Some(sig) {
                            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                                last_read_sig = Some(sig);
                                if content.contains(needle) {
                                    let summary =
                                        format!("File '{path_str}' now contains '{needle}'");
                                    rt.append_output_lines(
                                        &watch_id,
                                        vec![summary.clone()],
                                        Some(summary.clone()),
                                    );
                                    let _ = fire_tx
                                        .send(TargetTrigger {
                                            reason: WakeupReason::FileChanged,
                                            summary,
                                            payload: json!({"path": path_str, "needle": needle, "tail": tail_chars(&content, 2000), }),
                                            exit_code: None,
                                            suggested_next_action: None,
                                        })
                                        .await;
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => {
                last_size = None;
                last_read_sig = None;
                last_size_change = Instant::now();
            }
        }
        // Wait reactively on OS notify events (60s safety fallback when attached, 2s if unavailable),
        // computing the exact SizeStable deadline when non-empty instead of 50ms spinning.
        let safety_fallback = if fs_watch.is_some() {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(2)
        };
        let fallback_wait = match &condition {
            FileWatchCondition::SizeStable { stable_secs } => {
                if last_size.is_some_and(|sz| sz > 0) {
                    let target_dur = Duration::from_secs((*stable_secs).max(1));
                    let remaining = target_dur.saturating_sub(last_size_change.elapsed());
                    if remaining.is_zero() {
                        Duration::from_millis(10)
                    } else {
                        remaining.min(safety_fallback)
                    }
                } else {
                    safety_fallback
                }
            }
            _ => safety_fallback,
        };
        if let Some((_, ref mut rx)) = fs_watch {
            let watcher_closed = tokio::select! {
                ev = rx.recv() => {
                    if ev.is_some() {
                        // Coalesce rapid bursts of OS write notifications.
                        while rx.try_recv().is_ok() {}
                        false
                    } else {
                        true
                    }
                }
                _ = tokio::time::sleep(fallback_wait) => false,
            };
            if watcher_closed {
                fs_watch = None;
            }
        } else {
            tokio::time::sleep(fallback_wait).await;
        }
    }
}

fn shared_watch_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .pool_idle_timeout(Duration::from_secs(30))
                .tcp_keepalive(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

#[allow(clippy::too_many_arguments)]
async fn observe_http_target(
    rt: Arc<WatchRuntime>,
    watch_id: String,
    fire_tx: tokio::sync::mpsc::Sender<TargetTrigger>,
    http_client: Option<reqwest::Client>,
    url: String,
    expect_status: Option<u16>,
    body_contains: Option<String>,
    wake_on_error: bool,
    poll_interval_ms: u64,
) {
    let client = http_client.unwrap_or_else(shared_watch_http_client);
    let interval = Duration::from_millis(poll_interval_ms.clamp(500, 15_000));
    let mut consecutive_errs = 0u32;
    let mut unchanged_ticks = 0u32;
    let mut last_status: Option<u16> = None;

    loop {
        match client.get(&url).send().await {
            Ok(resp) => {
                consecutive_errs = 0;
                let status = resp.status().as_u16();
                let status_ok = match expect_status {
                    Some(exp) => status == exp,
                    None => (200..300).contains(&status),
                };
                if status_ok {
                    if let Some(ref needle) = body_contains {
                        let body = match resp.text().await {
                            Ok(text) => text,
                            Err(err) => {
                                tracing::warn!(
                                    watch_id = %watch_id,
                                    status = status,
                                    error = %err,
                                    "WatchRuntime HTTP target response body read failed; retrying with backoff"
                                );
                                unchanged_ticks = unchanged_ticks.saturating_add(1);
                                let sleep_dur = exponential_poll_backoff(
                                    interval,
                                    unchanged_ticks,
                                    Duration::from_secs(30),
                                );
                                tokio::time::sleep(sleep_dur).await;
                                continue;
                            }
                        };
                        if body.contains(needle) {
                            let summary = format!("HTTP endpoint ready: {url} (status {status})");
                            rt.append_output_lines(
                                &watch_id,
                                vec![summary.clone()],
                                Some(summary.clone()),
                            );
                            let _ = fire_tx
                                .send(TargetTrigger {
                                    reason: WakeupReason::HttpReady,
                                    summary,
                                    payload: json!({"url": url, "status": status, "body_preview": truncate_str(&body, 2000), }),
                                    exit_code: None,
                                    suggested_next_action: None,
                                })
                                .await;
                            return;
                        }
                    } else {
                        // Status satisfied and no body match required: skip downloading body entirely.
                        let summary = format!("HTTP endpoint ready: {url} (status {status})");
                        rt.append_output_lines(
                            &watch_id,
                            vec![summary.clone()],
                            Some(summary.clone()),
                        );
                        let _ = fire_tx
                            .send(TargetTrigger {
                                reason: WakeupReason::HttpReady,
                                summary,
                                payload: json!({"url": url, "status": status, "body_preview": "" }),
                                exit_code: None,
                                suggested_next_action: None,
                            })
                            .await;
                        return;
                    }
                }
                if last_status == Some(status) {
                    unchanged_ticks = unchanged_ticks.saturating_add(1);
                } else {
                    last_status = Some(status);
                    unchanged_ticks = 0;
                }
            }
            Err(err) => {
                consecutive_errs = consecutive_errs.saturating_add(1);
                if last_status.is_none() && consecutive_errs > 1 {
                    unchanged_ticks = unchanged_ticks.saturating_add(1);
                } else {
                    last_status = None;
                    unchanged_ticks = 0;
                }
                if wake_on_error && consecutive_errs >= 3 {
                    let summary =
                        format!("HTTP endpoint error ({consecutive_errs}x): {url} — {err}");
                    rt.append_output_lines(&watch_id, vec![summary.clone()], Some(summary.clone()));
                    let _ = fire_tx
                        .send(TargetTrigger {
                            reason: WakeupReason::Stalled,
                            summary,
                            payload: json!({ "url": url, "error": err.to_string() }),
                            exit_code: None,
                            suggested_next_action: None,
                        })
                        .await;
                    return;
                }
            }
        }
        let sleep_dur =
            exponential_poll_backoff(interval, unchanged_ticks, Duration::from_secs(30));
        tokio::time::sleep(sleep_dur).await;
    }
}

fn derive_command_title(cmd: &str) -> String {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return "Background Command".to_owned();
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    truncate_str(first_line, 44)
}

fn split_lines_capped(stdout: &str, stderr: &str) -> Vec<String> {
    let mut lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
    for l in stderr.lines() {
        lines.push(format!("[stderr] {l}"));
    }
    if lines.len() > MAX_OUTPUT_LINES_PER_TASK {
        let excess = lines.len() - MAX_OUTPUT_LINES_PER_TASK;
        lines.drain(0..excess);
    }
    lines
}

fn tail_lines(lines: &[String], max: usize) -> String {
    let start = lines.len().saturating_sub(max);
    lines[start..].join("\n")
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    text.chars().skip(total - max_chars).collect()
}

fn truncate_str(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_owned()
    } else {
        let mut s: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exponential_poll_backoff_progression_and_30s_cap() {
        let base = Duration::from_secs(1);
        let cap = Duration::from_secs(30);
        assert_eq!(exponential_poll_backoff(base, 0, cap), Duration::from_secs(1));
        assert_eq!(exponential_poll_backoff(base, 1, cap), Duration::from_secs(1));
        assert_eq!(exponential_poll_backoff(base, 2, cap), Duration::from_secs(2));
        assert_eq!(exponential_poll_backoff(base, 3, cap), Duration::from_secs(4));
        assert_eq!(exponential_poll_backoff(base, 4, cap), Duration::from_secs(8));
        assert_eq!(exponential_poll_backoff(base, 5, cap), Duration::from_secs(16));
        assert_eq!(exponential_poll_backoff(base, 6, cap), Duration::from_secs(30));
        assert_eq!(exponential_poll_backoff(base, 20, cap), Duration::from_secs(30));
    }
}
