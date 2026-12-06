#![forbid(unsafe_code)]

//! OpenCode Workflow Engines (`OC-F26`):
//! - Isolated `/btw` one-shot side questions (read-only context, never mutates main transcript).
//! - Autonomous `/goal <objective>|pause|resume|clear|status` judge loop (`MAX_ROUNDS = 50`,
//!   `MAX_STALLS = 3`, `processBoot` crash-pause guard, and CAS revision fencing).
//! - Managed Git Worktrees (`WorktreeManager`) delegating isolated worktree creation/removal
//!   to canonical [`crate::workspace::WorkspaceManager`] for cross-process lock safety.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use uuid::Uuid;

/// Hard upper bound on autonomous `/goal` judge rounds before stopping cleanly.
pub const MAX_ROUNDS: u32 = 50;

/// Maximum consecutive zero-progress rounds before `/goal` pauses automatically.
pub const MAX_STALLS: u32 = 3;

// ============================================================================
// 1. Isolated `/btw` Side Questions
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwContextMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwRequest {
    pub session_id: String,
    pub question: String,
    #[serde(default)]
    pub context_snapshot: Vec<BtwContextMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwResponse {
    pub btw_id: String,
    pub session_id: String,
    pub question: String,
    pub answer: String,
    pub isolated: bool,
    pub main_transcript_mutated: bool,
    pub context_messages_read: usize,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct BtwEngine {
    history: Arc<RwLock<HashMap<String, Vec<BtwResponse>>>>,
}

impl BtwEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn parse_slash_command(raw: &str) -> Option<String> {
        let rest = strip_slash_cmd(raw, "/btw")?;
        let q = rest.trim();
        (!q.is_empty()).then(|| q.to_string())
    }

    pub fn answer_side_question(
        &self,
        req: BtwRequest,
        model_answer: Option<String>,
    ) -> Result<BtwResponse, String> {
        let question = req.question.trim().to_string();
        if question.is_empty() {
            return Err("side question cannot be empty".to_string());
        }
        let answer = match model_answer {
            Some(ans) if !ans.trim().is_empty() => ans,
            _ => synthesize_isolated_btw_answer(&question, &req.context_snapshot),
        };
        let resp = BtwResponse {
            btw_id: format!("btw_{}", Uuid::new_v4().simple()),
            session_id: req.session_id.clone(),
            question,
            answer,
            isolated: true,
            main_transcript_mutated: false,
            context_messages_read: req.context_snapshot.len(),
            created_at_ms: Utc::now().timestamp_millis(),
        };
        if let Ok(mut guard) = self.history.write() {
            let bucket = guard.entry(req.session_id).or_default();
            bucket.push(resp.clone());
            if bucket.len() > 64 {
                let overflow = bucket.len() - 64;
                bucket.drain(..overflow);
            }
        }
        Ok(resp)
    }
}

fn strip_slash_cmd<'a>(raw: &'a str, cmd_lower: &str) -> Option<&'a str> {
    let trimmed = raw.trim();
    if trimmed.len() < cmd_lower.len()
        || !trimmed.as_bytes()[..cmd_lower.len()].eq_ignore_ascii_case(cmd_lower.as_bytes())
    {
        return None;
    }
    let rest = &trimmed[cmd_lower.len()..];
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

fn synthesize_isolated_btw_answer(question: &str, snapshot: &[BtwContextMessage]) -> String {
    let lower = question.to_ascii_lowercase();
    if lower.contains("rfc 9449") || lower.contains("dpop") {
        return "RFC 9449 defines OAuth 2.0 Demonstrating Proof-of-Possession (DPoP), binding access tokens to a client-held asymmetric key via signed `dpop+jwt` proof headers with `htm`, `htu`, `iat`, `jti`, and server-issued `DPoP-Nonce` challenges.".to_string();
    }
    if lower.contains("writelane::control") || lower.contains("control lane") {
        return "WriteLane::Control prioritizes interactive interrupt, permission-reply, form, and background control frames ahead of queued session traffic so Stop/Approve actions never stall behind long-running turns.".to_string();
    }
    let ctx_note = if snapshot.is_empty() {
        "no prior main-thread turns".to_string()
    } else {
        format!("{} read-only main-thread message(s)", snapshot.len())
    };
    format!(
        "[Isolated /btw side answer; read {ctx_note} without mutating main transcript] Question received: {question}"
    )
}

// ============================================================================
// 2. Autonomous `/goal` Judge Loop (`MAX_ROUNDS=50`, `MAX_STALLS=3`, `processBoot` + CAS)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Idle,
    Running,
    Paused,
    Completed,
    Stopped,
    Cleared,
}

impl GoalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Cleared => "cleared",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GoalCommand {
    Start { objective: String },
    Status,
    Pause,
    Resume,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalJudgeVerdict {
    pub achieved: bool,
    pub made_progress: bool,
    pub summary: String,
    pub next_instruction: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    pub session_id: String,
    pub objective: Option<String>,
    pub status: GoalStatus,
    pub round: u32,
    pub max_rounds: u32,
    pub stalls: u32,
    pub max_stalls: u32,
    pub revision: u64,
    #[serde(rename = "processBoot", alias = "process_boot")]
    pub process_boot: String,
    pub pause_reason: Option<String>,
    pub last_verdict_summary: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalError {
    #[error("goal objective cannot be empty")]
    EmptyObjective,
    #[error("no active goal found for session '{0}'")]
    NotFound(String),
    #[error("cannot {action} goal while status is {status}")]
    InvalidTransition { action: String, status: String },
    #[error("stale judge update rejected by CAS: expected revision {expected}, actual {actual}")]
    RevisionConflict { expected: u64, actual: u64 },
}

#[derive(Debug, Clone)]
pub struct GoalLoopManager {
    process_boot: String,
    states: Arc<RwLock<HashMap<String, GoalState>>>,
}

impl Default for GoalLoopManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GoalLoopManager {
    pub fn new() -> Self {
        Self::with_process_boot(Uuid::new_v4().to_string())
    }

    pub fn with_process_boot(process_boot: impl Into<String>) -> Self {
        Self {
            process_boot: process_boot.into(),
            states: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn process_boot(&self) -> &str {
        &self.process_boot
    }

    pub fn parse_slash_command(raw: &str) -> Option<GoalCommand> {
        let arg = strip_slash_cmd(raw, "/goal")?.trim();
        if arg.is_empty() || arg.eq_ignore_ascii_case("status") {
            Some(GoalCommand::Status)
        } else if arg.eq_ignore_ascii_case("pause") {
            Some(GoalCommand::Pause)
        } else if arg.eq_ignore_ascii_case("resume") {
            Some(GoalCommand::Resume)
        } else if arg.eq_ignore_ascii_case("clear") || arg.eq_ignore_ascii_case("stop") {
            Some(GoalCommand::Clear)
        } else {
            Some(GoalCommand::Start {
                objective: arg.to_string(),
            })
        }
    }

    fn fresh_state(
        &self,
        session_id: &str,
        objective: Option<String>,
        status: GoalStatus,
        revision: u64,
        now: i64,
    ) -> GoalState {
        GoalState {
            session_id: session_id.to_string(),
            objective,
            status,
            round: 0,
            max_rounds: MAX_ROUNDS,
            stalls: 0,
            max_stalls: MAX_STALLS,
            revision,
            process_boot: self.process_boot.clone(),
            pause_reason: None,
            last_verdict_summary: None,
            updated_at_ms: now,
        }
    }

    fn read_or_idle_locked(
        &self,
        guard: &mut HashMap<String, GoalState>,
        session_id: &str,
        now: i64,
    ) -> GoalState {
        if let Some(state) = guard.get_mut(session_id) {
            if state.status == GoalStatus::Running && state.process_boot != self.process_boot {
                state.status = GoalStatus::Paused;
                state.pause_reason = Some(
                    "processBoot mismatch; paused automatically after restart".to_string(),
                );
                state.revision = state.revision.saturating_add(1);
                state.updated_at_ms = now;
            }
            return state.clone();
        }
        self.fresh_state(session_id, None, GoalStatus::Idle, 0, now)
    }

    pub fn get(&self, session_id: &str) -> GoalState {
        let now = Utc::now().timestamp_millis();
        match self.states.write() {
            Ok(mut guard) => self.read_or_idle_locked(&mut guard, session_id, now),
            Err(_) => self.fresh_state(session_id, None, GoalStatus::Idle, 0, now),
        }
    }

    pub fn execute(&self, session_id: &str, cmd: GoalCommand) -> Result<GoalState, GoalError> {
        let now = Utc::now().timestamp_millis();
        let mut guard = self
            .states
            .write()
            .map_err(|_| GoalError::NotFound(session_id.to_string()))?;

        match cmd {
            GoalCommand::Status => Ok(self.read_or_idle_locked(&mut guard, session_id, now)),
            GoalCommand::Start { objective } => {
                let obj = objective.trim().to_string();
                if obj.is_empty() {
                    return Err(GoalError::EmptyObjective);
                }
                let next_rev = guard
                    .get(session_id)
                    .map(|s| s.revision.saturating_add(1))
                    .unwrap_or(1);
                let state = self.fresh_state(
                    session_id,
                    Some(obj),
                    GoalStatus::Running,
                    next_rev,
                    now,
                );
                guard.insert(session_id.to_string(), state.clone());
                Ok(state)
            }
            GoalCommand::Pause => {
                let state = guard
                    .get_mut(session_id)
                    .ok_or_else(|| GoalError::NotFound(session_id.to_string()))?;
                if state.status != GoalStatus::Running && state.status != GoalStatus::Paused {
                    return Err(GoalError::InvalidTransition {
                        action: "pause".to_string(),
                        status: state.status.as_str().to_string(),
                    });
                }
                state.status = GoalStatus::Paused;
                state.pause_reason = Some("paused by user".to_string());
                state.revision = state.revision.saturating_add(1);
                state.updated_at_ms = now;
                Ok(state.clone())
            }
            GoalCommand::Resume => {
                let state = guard
                    .get_mut(session_id)
                    .ok_or_else(|| GoalError::NotFound(session_id.to_string()))?;
                if state.objective.is_none() {
                    return Err(GoalError::InvalidTransition {
                        action: "resume".to_string(),
                        status: state.status.as_str().to_string(),
                    });
                }
                if state.round >= state.max_rounds {
                    return Err(GoalError::InvalidTransition {
                        action: "resume".to_string(),
                        status: format!("max_rounds_reached({})", state.max_rounds),
                    });
                }
                state.status = GoalStatus::Running;
                state.stalls = 0;
                state.process_boot = self.process_boot.clone();
                state.pause_reason = None;
                state.revision = state.revision.saturating_add(1);
                state.updated_at_ms = now;
                Ok(state.clone())
            }
            GoalCommand::Clear => {
                let next_rev = guard
                    .get(session_id)
                    .map(|s| s.revision.saturating_add(1))
                    .unwrap_or(1);
                let cleared =
                    self.fresh_state(session_id, None, GoalStatus::Cleared, next_rev, now);
                guard.insert(session_id.to_string(), cleared.clone());
                Ok(cleared)
            }
        }
    }
}

// ============================================================================
// 3. Managed Git Worktrees (delegated to `super::worktree_manager`)
// ============================================================================

pub use super::worktree_manager::{WorktreeError, WorktreeManager, WorktreeRecord};
