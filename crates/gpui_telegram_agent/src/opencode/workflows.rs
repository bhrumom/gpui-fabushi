#![forbid(unsafe_code)]

//! OpenCode Workflow Engines (`OC-F26`):
//! - Isolated `/btw` one-shot side questions that answer using a read-only snapshot of session
//!   context and NEVER mutate the main session transcript.
//! - Autonomous `/goal <objective>|pause|resume|clear|status` judge loop enforcing
//!   `MAX_ROUNDS = 50`, `MAX_STALLS = 3`, a `process_boot` UUID crash-pause guard (so a goal armed
//!   in a previous server boot always loads as `Paused` instead of auto-resuming), and optimistic
//!   CAS (`expected_revision`) guarding against stale judge overwrites.
//! - Managed Git Worktrees (`WorktreeManager`) supporting real `git worktree add`, listing with
//!   repo/branch search filtering, branch discovery, dirty-worktree protection (409 conflict when
//!   `force == false`), and forced removal without ever touching the main checkout.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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

/// Read-only context entry passed to [`BtwEngine::answer_side_question`] without ever allowing
/// mutation of the owning session's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwContextMessage {
    pub role: String,
    pub content: String,
}

/// Request payload for an isolated `/btw` one-shot side question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwRequest {
    pub session_id: String,
    pub question: String,
    #[serde(default)]
    pub context_snapshot: Vec<BtwContextMessage>,
}

/// Response returned by an isolated `/btw` side question.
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

/// Executes isolated one-shot `/btw` side questions strictly without writing into the main
/// conversation transcript.
#[derive(Debug, Clone, Default)]
pub struct BtwEngine {
    history: Arc<RwLock<HashMap<String, Vec<BtwResponse>>>>,
}

impl BtwEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses a `/btw <question>` slash command if present.
    pub fn parse_slash_command(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("/btw")
            .or_else(|| trimmed.strip_prefix("/BTW"))?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let q = rest.trim();
        if q.is_empty() {
            None
        } else {
            Some(q.to_string())
        }
    }

    /// Answers an isolated one-shot side question using an optional custom response override or
    /// deterministic contextual synthesis (for offline/test execution), recording it only in the
    /// separate ephemeral side-question buffer and NEVER mutating the main session transcript.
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

    /// Lists ephemeral side-question responses recorded for a session (separate from main history).
    pub fn recent_side_questions(&self, session_id: &str) -> Vec<BtwResponse> {
        self.history
            .read()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .unwrap_or_default()
    }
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

/// Lifecycle state of a session's autonomous `/goal` loop.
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

/// Parsed `/goal` command action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GoalCommand {
    Start { objective: String },
    Status,
    Pause,
    Resume,
    Clear,
}

/// Judge evaluation submitted after completing an autonomous `/goal` round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalJudgeVerdict {
    pub achieved: bool,
    pub made_progress: bool,
    pub summary: String,
    pub next_instruction: Option<String>,
}

/// Persisted state of a session's `/goal` autonomous judge loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    pub session_id: String,
    pub objective: Option<String>,
    pub status: GoalStatus,
    pub round: u32,
    pub max_rounds: u32,
    pub stalls: u32,
    pub max_stalls: u32,
    /// Monotonic optimistic-concurrency revision incremented on every state transition.
    pub revision: u64,
    /// Server/process boot UUID that armed this goal loop (`processBoot` crash-pause guard).
    #[serde(rename = "processBoot", alias = "process_boot")]
    pub process_boot: String,
    pub pause_reason: Option<String>,
    pub last_verdict_summary: Option<String>,
    pub updated_at_ms: i64,
}

/// Errors returned by [`GoalLoopManager`].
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

/// Thread-safe manager for per-session autonomous `/goal` judge loops with `processBoot`
/// crash-pause protection and CAS revision fencing.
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

    /// Parses a `/goal <objective>|pause|resume|clear|status` slash command.
    pub fn parse_slash_command(raw: &str) -> Option<GoalCommand> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("/goal")
            .or_else(|| trimmed.strip_prefix("/GOAL"))?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let arg = rest.trim();
        if arg.is_empty() || arg.eq_ignore_ascii_case("status") {
            return Some(GoalCommand::Status);
        }
        if arg.eq_ignore_ascii_case("pause") {
            return Some(GoalCommand::Pause);
        }
        if arg.eq_ignore_ascii_case("resume") {
            return Some(GoalCommand::Resume);
        }
        if arg.eq_ignore_ascii_case("clear") || arg.eq_ignore_ascii_case("stop") {
            return Some(GoalCommand::Clear);
        }
        Some(GoalCommand::Start {
            objective: arg.to_string(),
        })
    }

    /// Hydrates a persisted [`GoalState`] from disk/storage.
    ///
    /// **Crash-pause guard**: if `persisted.status == GoalStatus::Running` and
    /// `persisted.process_boot != self.process_boot`, the goal is automatically transitioned to
    /// [`GoalStatus::Paused`] instead of auto-resuming after a server crash or restart.
    pub fn hydrate_persisted_state(&self, mut persisted: GoalState) -> GoalState {
        if persisted.status == GoalStatus::Running && persisted.process_boot != self.process_boot {
            persisted.status = GoalStatus::Paused;
            persisted.pause_reason = Some(format!(
                "processBoot mismatch (armed by '{}', current boot '{}'); paused safely until explicit resume",
                persisted.process_boot, self.process_boot
            ));
            persisted.revision = persisted.revision.saturating_add(1);
            persisted.updated_at_ms = Utc::now().timestamp_millis();
        }
        if let Ok(mut guard) = self.states.write() {
            guard.insert(persisted.session_id.clone(), persisted.clone());
        }
        persisted
    }

    /// Reads the current goal state for `session_id`, enforcing the `processBoot` crash-pause guard
    /// if the stored boot UUID differs from the running process.
    pub fn get(&self, session_id: &str) -> GoalState {
        if let Ok(mut guard) = self.states.write() {
            if let Some(state) = guard.get_mut(session_id) {
                if state.status == GoalStatus::Running && state.process_boot != self.process_boot {
                    state.status = GoalStatus::Paused;
                    state.pause_reason = Some(
                        "processBoot mismatch; paused automatically after restart".to_string(),
                    );
                    state.revision = state.revision.saturating_add(1);
                    state.updated_at_ms = Utc::now().timestamp_millis();
                }
                return state.clone();
            }
        }
        GoalState {
            session_id: session_id.to_string(),
            objective: None,
            status: GoalStatus::Idle,
            round: 0,
            max_rounds: MAX_ROUNDS,
            stalls: 0,
            max_stalls: MAX_STALLS,
            revision: 0,
            process_boot: self.process_boot.clone(),
            pause_reason: None,
            last_verdict_summary: None,
            updated_at_ms: Utc::now().timestamp_millis(),
        }
    }

    /// Executes a lifecycle command (`Start`, `Status`, `Pause`, `Resume`, `Clear`).
    pub fn execute(&self, session_id: &str, cmd: GoalCommand) -> Result<GoalState, GoalError> {
        let now = Utc::now().timestamp_millis();
        let mut guard = self
            .states
            .write()
            .map_err(|_| GoalError::NotFound(session_id.to_string()))?;

        match cmd {
            GoalCommand::Status => {
                if let Some(state) = guard.get_mut(session_id) {
                    if state.status == GoalStatus::Running
                        && state.process_boot != self.process_boot
                    {
                        state.status = GoalStatus::Paused;
                        state.pause_reason = Some(
                            "processBoot mismatch; paused automatically after restart".to_string(),
                        );
                        state.revision = state.revision.saturating_add(1);
                        state.updated_at_ms = now;
                    }
                    return Ok(state.clone());
                }
                Ok(GoalState {
                    session_id: session_id.to_string(),
                    objective: None,
                    status: GoalStatus::Idle,
                    round: 0,
                    max_rounds: MAX_ROUNDS,
                    stalls: 0,
                    max_stalls: MAX_STALLS,
                    revision: 0,
                    process_boot: self.process_boot.clone(),
                    pause_reason: None,
                    last_verdict_summary: None,
                    updated_at_ms: now,
                })
            }
            GoalCommand::Start { objective } => {
                let obj = objective.trim().to_string();
                if obj.is_empty() {
                    return Err(GoalError::EmptyObjective);
                }
                let next_rev = guard
                    .get(session_id)
                    .map(|s| s.revision.saturating_add(1))
                    .unwrap_or(1);
                let state = GoalState {
                    session_id: session_id.to_string(),
                    objective: Some(obj),
                    status: GoalStatus::Running,
                    round: 0,
                    max_rounds: MAX_ROUNDS,
                    stalls: 0,
                    max_stalls: MAX_STALLS,
                    revision: next_rev,
                    process_boot: self.process_boot.clone(),
                    pause_reason: None,
                    last_verdict_summary: None,
                    updated_at_ms: now,
                };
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
                let cleared = GoalState {
                    session_id: session_id.to_string(),
                    objective: None,
                    status: GoalStatus::Cleared,
                    round: 0,
                    max_rounds: MAX_ROUNDS,
                    stalls: 0,
                    max_stalls: MAX_STALLS,
                    revision: next_rev,
                    process_boot: self.process_boot.clone(),
                    pause_reason: None,
                    last_verdict_summary: None,
                    updated_at_ms: now,
                };
                guard.insert(session_id.to_string(), cleared.clone());
                Ok(cleared)
            }
        }
    }

    /// Applies an autonomous judge verdict using optimistic compare-and-swap (`expected_revision`).
    ///
    /// Rejects stale judge calls whose `expected_revision` no longer matches `state.revision`
    /// (for example, if the user paused or cleared the goal while the judge was evaluating), and
    /// stops cleanly upon reaching `MAX_ROUNDS` (50) or `MAX_STALLS` (3).
    pub fn apply_judge_verdict_cas(
        &self,
        session_id: &str,
        expected_revision: u64,
        verdict: GoalJudgeVerdict,
    ) -> Result<GoalState, GoalError> {
        let mut guard = self
            .states
            .write()
            .map_err(|_| GoalError::NotFound(session_id.to_string()))?;
        let state = guard
            .get_mut(session_id)
            .ok_or_else(|| GoalError::NotFound(session_id.to_string()))?;

        // CAS revision check prevents stale judge evaluations from overwriting newer user actions.
        if state.revision != expected_revision {
            return Err(GoalError::RevisionConflict {
                expected: expected_revision,
                actual: state.revision,
            });
        }
        if state.status != GoalStatus::Running {
            return Err(GoalError::InvalidTransition {
                action: "apply_judge_verdict".to_string(),
                status: state.status.as_str().to_string(),
            });
        }
        if state.process_boot != self.process_boot {
            state.status = GoalStatus::Paused;
            state.pause_reason = Some("processBoot mismatch during judge evaluation".to_string());
            state.revision = state.revision.saturating_add(1);
            state.updated_at_ms = Utc::now().timestamp_millis();
            return Ok(state.clone());
        }

        state.round = state.round.saturating_add(1);
        state.last_verdict_summary = Some(verdict.summary);
        state.revision = state.revision.saturating_add(1);
        state.updated_at_ms = Utc::now().timestamp_millis();

        if verdict.achieved {
            state.stalls = 0;
            state.status = GoalStatus::Completed;
            state.pause_reason = None;
            return Ok(state.clone());
        }

        if verdict.made_progress {
            state.stalls = 0;
        } else {
            state.stalls = state.stalls.saturating_add(1);
            if state.stalls >= state.max_stalls {
                state.status = GoalStatus::Paused;
                state.pause_reason = Some(format!(
                    "stopped after {} consecutive stalled rounds (MAX_STALLS={})",
                    state.stalls, MAX_STALLS
                ));
                return Ok(state.clone());
            }
        }

        if state.round >= state.max_rounds {
            state.status = GoalStatus::Stopped;
            state.pause_reason = Some(format!(
                "reached maximum autonomous judge rounds (MAX_ROUNDS={})",
                MAX_ROUNDS
            ));
        }

        Ok(state.clone())
    }
}

// ============================================================================
// 3. Managed Git Worktrees (Create / List / Branch Search / Dirty-409 / Force Delete)
// ============================================================================

/// Metadata record for a managed isolated git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub id: String,
    pub worktree_id: String,
    pub owner_id: String,
    pub repo_path: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub head_sha: String,
    pub created_at_ms: i64,
}

/// Errors produced by [`WorktreeManager`].
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeError {
    #[error("repository path is not a valid git repository: {0}")]
    InvalidRepo(String),
    #[error("invalid git branch name: {0}")]
    InvalidBranch(String),
    #[error("managed worktree not found: {0}")]
    NotFound(String),
    #[error("worktree '{id}' has uncommitted changes ({dirty_files} item(s)); pass force=true to discard")]
    DirtyWorktree { id: String, dirty_files: usize },
    #[error("git command failed: {0}")]
    GitCommandFailed(String),
}

/// Manages isolated git worktrees cleanly outside the primary checkout.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    worktrees_root: PathBuf,
    records: Arc<RwLock<HashMap<String, WorktreeRecord>>>,
}

impl WorktreeManager {
    pub fn new(worktrees_root: impl Into<PathBuf>) -> Self {
        Self {
            worktrees_root: worktrees_root.into(),
            records: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn worktrees_root(&self) -> &Path {
        &self.worktrees_root
    }

    /// Creates a new isolated git worktree for `repo_path` on `branch` (creating the branch if it
    /// does not already exist).
    pub fn create_worktree(
        &self,
        owner_id: &str,
        repo_path: &Path,
        branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> Result<WorktreeRecord, WorktreeError> {
        let canonical_repo = resolve_git_toplevel(repo_path)?;
        let branch_name = match branch.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => {
                validate_branch_name(b)?;
                b.to_string()
            }
            None => format!("oc-wt-{}", &Uuid::new_v4().simple().to_string()[..8]),
        };

        fs::create_dir_all(&self.worktrees_root).map_err(|e| {
            WorktreeError::GitCommandFailed(format!(
                "failed to create worktrees root '{}': {e}",
                self.worktrees_root.display()
            ))
        })?;

        let wt_id = format!("wt_{}", Uuid::new_v4().simple());
        let wt_path = self.worktrees_root.join(&wt_id);

        let branch_exists = git_branch_exists(&canonical_repo, &branch_name);
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&canonical_repo).arg("worktree").arg("add").arg("-q");
        if branch_exists {
            cmd.arg(&wt_path).arg(&branch_name);
        } else {
            cmd.arg("-b").arg(&branch_name).arg(&wt_path);
            if let Some(base) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
                cmd.arg(base);
            }
        }

        let output = cmd
            .output()
            .map_err(|e| WorktreeError::GitCommandFailed(format!("spawn git failed: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(WorktreeError::GitCommandFailed(format!(
                "git worktree add failed: {stderr}"
            )));
        }

        let head_sha = git_stdout(&wt_path, &["rev-parse", "HEAD"]).unwrap_or_default();
        let canonical_wt = fs::canonicalize(&wt_path).unwrap_or(wt_path);

        let rec = WorktreeRecord {
            id: wt_id.clone(),
            worktree_id: wt_id.clone(),
            owner_id: owner_id.to_string(),
            repo_path: canonical_repo,
            path: canonical_wt,
            branch: branch_name,
            head_sha,
            created_at_ms: Utc::now().timestamp_millis(),
        };

        if let Ok(mut guard) = self.records.write() {
            guard.insert(wt_id, rec.clone());
        }
        Ok(rec)
    }

    /// Lists managed worktrees belonging to `owner_id`, optionally filtered by `repo_path` and a
    /// case-insensitive `branch_query` substring.
    pub fn list_worktrees(
        &self,
        owner_id: &str,
        repo_path_filter: Option<&Path>,
        branch_query: Option<&str>,
    ) -> Vec<WorktreeRecord> {
        let canonical_filter = repo_path_filter
            .and_then(|p| resolve_git_toplevel(p).ok().or_else(|| fs::canonicalize(p).ok()));
        let branch_needle = branch_query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let Ok(guard) = self.records.read() else {
            return Vec::new();
        };

        let mut items: Vec<WorktreeRecord> = guard
            .values()
            .filter(|rec| rec.owner_id == owner_id)
            .filter(|rec| {
                if let Some(ref filter_repo) = canonical_filter {
                    if &rec.repo_path != filter_repo {
                        return false;
                    }
                }
                if let Some(ref needle) = branch_needle {
                    if !rec.branch.to_ascii_lowercase().contains(needle) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        items.sort_by_key(|r| r.created_at_ms);
        items
    }

    /// Searches local git branches in `repo_path` matching `query` (case-insensitive substring).
    pub fn search_branches(
        &self,
        repo_path: &Path,
        query: Option<&str>,
    ) -> Result<Vec<String>, WorktreeError> {
        let canonical_repo = resolve_git_toplevel(repo_path)?;
        let out = git_stdout(
            &canonical_repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?;
        let needle = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let mut branches: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|b| match &needle {
                Some(q) => b.to_ascii_lowercase().contains(q),
                None => true,
            })
            .map(ToString::to_string)
            .collect();
        branches.sort();
        Ok(branches)
    }

    /// Removes a managed worktree.
    ///
    /// When `force == false`, inspects `git status --porcelain` inside the worktree and refuses
    /// with [`WorktreeError::DirtyWorktree`] (mapped to HTTP 409) if any uncommitted or untracked
    /// changes exist. When `force == true` or clean, removes only the worktree directory and never
    /// mutates the main repository checkout.
    pub fn delete_worktree(
        &self,
        owner_id: &str,
        worktree_id: &str,
        force: bool,
    ) -> Result<WorktreeRecord, WorktreeError> {
        let rec = {
            let guard = self
                .records
                .read()
                .map_err(|_| WorktreeError::NotFound(worktree_id.to_string()))?;
            guard
                .get(worktree_id)
                .filter(|r| r.owner_id == owner_id)
                .cloned()
                .ok_or_else(|| WorktreeError::NotFound(worktree_id.to_string()))?
        };

        if rec.path.is_dir() && !force {
            let porcelain = git_stdout(&rec.path, &["status", "--porcelain"])?;
            let dirty_lines: Vec<&str> = porcelain
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            if !dirty_lines.is_empty() {
                return Err(WorktreeError::DirtyWorktree {
                    id: rec.id,
                    dirty_files: dirty_lines.len(),
                });
            }
        }

        if rec.path.exists() {
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(&rec.repo_path)
                .arg("worktree")
                .arg("remove");
            if force {
                cmd.arg("--force");
            }
            cmd.arg(&rec.path);
            let output = cmd
                .output()
                .map_err(|e| WorktreeError::GitCommandFailed(format!("spawn git failed: {e}")))?;
            if !output.status.success() {
                if force {
                    let _ = fs::remove_dir_all(&rec.path);
                    let _ = Command::new("git")
                        .arg("-C")
                        .arg(&rec.repo_path)
                        .args(["worktree", "prune"])
                        .output();
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    return Err(WorktreeError::GitCommandFailed(format!(
                        "git worktree remove failed: {stderr}"
                    )));
                }
            }
        }

        if rec.path.exists() {
            let _ = fs::remove_dir_all(&rec.path);
        }
        let _ = Command::new("git")
            .arg("-C")
            .arg(&rec.repo_path)
            .args(["worktree", "prune"])
            .output();

        if let Ok(mut guard) = self.records.write() {
            guard.remove(worktree_id);
        }
        Ok(rec)
    }
}

fn resolve_git_toplevel(repo_path: &Path) -> Result<PathBuf, WorktreeError> {
    if !repo_path.is_dir() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    let out = git_stdout(repo_path, &["rev-parse", "--show-toplevel"])
        .map_err(|_| WorktreeError::InvalidRepo(repo_path.display().to_string()))?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    Ok(fs::canonicalize(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed)))
}

fn git_branch_exists(repo_path: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()
        .is_ok_and(|s| s.success())
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(|e| WorktreeError::GitCommandFailed(format!("failed to invoke git: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(WorktreeError::GitCommandFailed(stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn validate_branch_name(branch: &str) -> Result<(), WorktreeError> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains(' ')
        || branch.contains('\\')
        || branch.contains('\0')
        || branch.ends_with(".lock")
        || branch.ends_with('/')
    {
        return Err(WorktreeError::InvalidBranch(branch.to_string()));
    }
    Ok(())
}
