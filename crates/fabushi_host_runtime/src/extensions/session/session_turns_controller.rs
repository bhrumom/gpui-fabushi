use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnExecutionPhase {
    Admitted,
    Running,
    Completed,
    Cancelled,
    TimedOut,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationTurn {
    pub turn_index: u32,
    pub user_input: String,
    pub agent_output: Option<String>,
    pub model_override: Option<String>,
    pub started_at_ms: u64,
    pub completed_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveTurnExecution {
    pub turn_index: u32,
    pub turn_id: String,
    pub session_id: String,
    pub prompt: String,
    pub model_override: Option<String>,
    pub phase: TurnExecutionPhase,
    pub started_at_ms: u64,
    pub deadline_ms: Option<u64>,
    pub cancellation_reason: Option<String>,
    pub transcript_entry_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowUpTurn {
    pub follow_up_id: String,
    pub session_id: String,
    pub prompt: String,
    pub model_override: Option<String>,
    pub enqueued_at_ms: u64,
    pub priority: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnAdmissionResult {
    Admitted(u32),
    Queued(u32),
    RejectedConflict(String),
    RejectedFenced(String),
}

#[derive(Default)]
struct SessionTurnState {
    history: Vec<ConversationTurn>,
    active_turn: Option<ActiveTurnExecution>,
    follow_up_queue: VecDeque<FollowUpTurn>,
    cancellation_flags: HashMap<String, String>,
}

#[derive(Clone, Default)]
pub struct SessionTurnsController {
    sessions: Arc<Mutex<HashMap<String, SessionTurnState>>>,
    max_turn_lease: Duration,
}

impl SessionTurnsController {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            max_turn_lease: Duration::from_secs(300),
        }
    }













}

fn current_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
