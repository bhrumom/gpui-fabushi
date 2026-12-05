//! Protocol-pure local coding CLI driver contracts (`fabushi_harness::drivers`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

/// Supported local coding CLI / ACP driver kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodingDriverKind {
    #[default]
    ClaudeCode,
    Codex,
    OpenCode,
    CursorCli,
    Antigravity,
    AcpCustom,
}

impl CodingDriverKind {
    pub const ALL: [Self; 6] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
        Self::CursorCli,
        Self::Antigravity,
        Self::AcpCustom,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::OpenCode => "open_code",
            Self::CursorCli => "cursor_cli",
            Self::Antigravity => "antigravity",
            Self::AcpCustom => "acp_custom",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "Fabushi Code",
            Self::CursorCli => "Cursor CLI",
            Self::Antigravity => "Antigravity",
            Self::AcpCustom => "Custom ACP",
        }
    }

    pub fn supports_acp(&self) -> bool {
        matches!(self, Self::OpenCode | Self::CursorCli | Self::AcpCustom)
    }
}

/// Execution approval policy for local coding agent file edits and tool commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriverPermissionMode {
    #[default]
    Ask,
    AutoEdit,
    FullAccess,
}

/// Human decision for an interactive coding tool/command approval prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverApprovalDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

/// Token and cost telemetry emitted by a local coding CLI turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DriverTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// Discovery record for a local coding CLI binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DetectedDriver {
    pub kind: CodingDriverKind,
    pub display_name: String,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub installed: bool,
    pub supports_acp: bool,
    pub login_hint: String,
}

/// Streamed events emitted during a single coding CLI driver turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DriverEvent {
    TurnStarted {
        turn_id: String,
        provider_session_id: Option<String>,
        workspace_path: String,
        worktree_path: Option<String>,
        git_branch: Option<String>,
        turn_idx: u64,
    },
    Activity {
        turn_id: String,
        state: String,
        detail: Option<String>,
    },
    ThinkingDelta {
        turn_id: String,
        delta: String,
    },
    TextDelta {
        turn_id: String,
        delta: String,
    },
    ToolStep {
        turn_id: String,
        call_id: String,
        tool_name: String,
        title: String,
        status: String,
        output_preview: Option<String>,
    },
    ApprovalRequested {
        turn_id: String,
        request_id: String,
        kind: String,
        title: String,
        detail: String,
        rule_key: String,
    },
}

pub const DEFAULT_RPC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
pub const DEFAULT_TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
pub const DEFAULT_TURN_TOTAL_TIMEOUT: Duration = Duration::from_secs(1800);

/// Configurable timeouts applied across driver handshakes, approvals, and turn loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverTimeouts {
    pub rpc_handshake: Duration,
    pub approval: Duration,
    pub turn_idle: Duration,
    pub turn_total: Duration,
}

impl Default for DriverTimeouts {
    fn default() -> Self {
        Self {
            rpc_handshake: DEFAULT_RPC_HANDSHAKE_TIMEOUT,
            approval: DEFAULT_APPROVAL_TIMEOUT,
            turn_idle: DEFAULT_TURN_IDLE_TIMEOUT,
            turn_total: DEFAULT_TURN_TOTAL_TIMEOUT,
        }
    }
}

impl DriverTimeouts {
    /// Fails fast at step 1 if any configured timeout is zero or inconsistent.
    pub fn validate(&self) -> Result<(), String> {
        if self.rpc_handshake.is_zero() {
            return Err(
                "Invalid DriverTimeouts: `rpc_handshake` cannot be 0ms. Fix: use DEFAULT_RPC_HANDSHAKE_TIMEOUT (30s) or a positive Duration."
                    .into(),
            );
        }
        if self.approval.is_zero() {
            return Err(
                "Invalid DriverTimeouts: `approval` cannot be 0ms. Fix: use DEFAULT_APPROVAL_TIMEOUT (300s) or a positive Duration."
                    .into(),
            );
        }
        if self.turn_idle.is_zero() {
            return Err(
                "Invalid DriverTimeouts: `turn_idle` cannot be 0ms. Fix: use DEFAULT_TURN_IDLE_TIMEOUT (180s) or a positive Duration."
                    .into(),
            );
        }
        if self.turn_total.is_zero() {
            return Err(
                "Invalid DriverTimeouts: `turn_total` cannot be 0ms. Fix: use DEFAULT_TURN_TOTAL_TIMEOUT (1800s) or a positive Duration."
                    .into(),
            );
        }
        Ok(())
    }
}

/// Input specification for executing a single coding CLI driver turn.
#[derive(Debug, Clone)]
pub struct DriverTurnRequest {
    pub turn_id: String,
    pub turn_idx: u64,
    pub prompt: String,
    pub cwd: PathBuf,
    pub provider_kind: CodingDriverKind,
    pub permission_mode: DriverPermissionMode,
    pub provider_session_id: Option<String>,
    pub model: Option<String>,
    pub executable_override: Option<String>,
    pub extra_args: Vec<String>,
    pub workspace_path_for_event: String,
    pub worktree_path_for_event: Option<String>,
    pub git_branch_for_event: Option<String>,
}

impl DriverTurnRequest {
    /// Step-1 fail-fast validation before spawning any local CLI driver subprocess.
    pub fn validate(&self) -> Result<(), String> {
        if self.turn_id.trim().is_empty() {
            return Err(
                "Invalid DriverTurnRequest: `turn_id` cannot be empty. Fix: pass a unique turn identifier (e.g. `turn_<uuid>`)."
                    .into(),
            );
        }
        if self.prompt.trim().is_empty() {
            return Err(
                "Invalid DriverTurnRequest: `prompt` cannot be empty. Fix: provide a non-empty instruction string."
                    .into(),
            );
        }
        if !self.cwd.is_dir() {
            return Err(format!(
                "Invalid DriverTurnRequest: working directory `cwd` (`{}`) does not exist or is not a directory. Fix: create the workspace directory or set `cwd` to an existing directory.",
                self.cwd.display()
            ));
        }
        if self.extra_args.iter().any(|a| a.contains('\0')) {
            return Err(
                "Invalid DriverTurnRequest: `extra_args` contains a NUL byte. Fix: remove embedded NUL characters."
                    .into(),
            );
        }
        if self.provider_kind == CodingDriverKind::AcpCustom
            && self
                .executable_override
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            return Err(
                "Invalid DriverTurnRequest: `provider_kind=acp_custom` requires `executable_override`. Fix: set `executable_override` to the ACP-compatible binary path."
                    .into(),
            );
        }
        Ok(())
    }
}

/// Output summary produced by a coding CLI driver turn.
#[derive(Debug, Clone, Default)]
pub struct DriverTurnOutput {
    pub ok: bool,
    pub cancelled: bool,
    pub final_text: String,
    pub error: Option<String>,
    pub provider_session_id: Option<String>,
    pub token_usage: Option<DriverTokenUsage>,
}

/// Shared execution hooks handed to each driver during a turn.
#[derive(Clone)]
pub struct DriverContext {
    pub turn_id: String,
    pub turn_idx: u64,
    pub permission_mode: DriverPermissionMode,
    pub emit: mpsc::UnboundedSender<DriverEvent>,
    pub cancel_rx: watch::Receiver<bool>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<DriverApprovalDecision>>>>,
    pub session_allow_rules: Arc<RwLock<HashSet<String>>>,
    pub timeouts: DriverTimeouts,
}

impl DriverContext {
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Waits strictly until cancellation is explicitly signaled (`true`).
    ///
    /// If the cancellation sender is dropped without sending `true`, this stays pending
    /// instead of falsely cancelling the active turn.
    pub async fn wait_cancelled(&mut self) {
        if *self.cancel_rx.borrow() {
            return;
        }
        while self.cancel_rx.changed().await.is_ok() {
            if *self.cancel_rx.borrow() {
                return;
            }
        }
        if !*self.cancel_rx.borrow() {
            std::future::pending::<()>().await;
        }
    }

    pub fn emit_event(&self, ev: DriverEvent) {
        let _ = self.emit.send(ev);
    }

    /// Requests interactive human approval unless `FullAccess` or a value-bound session rule matches.
    pub async fn request_approval(
        &mut self,
        request_id: String,
        kind: &str,
        title: &str,
        detail: &str,
        rule_key: &str,
    ) -> DriverApprovalDecision {
        let started = std::time::Instant::now();
        if self.permission_mode == DriverPermissionMode::FullAccess {
            return DriverApprovalDecision::AllowOnce;
        }
        if self.permission_mode == DriverPermissionMode::AutoEdit
            && matches!(kind, "edit" | "write" | "file_edit")
        {
            return DriverApprovalDecision::AllowOnce;
        }
        if !rule_key.is_empty() && self.session_allow_rules.read().contains(rule_key) {
            return DriverApprovalDecision::AllowSession;
        }
        let (tx, rx) = oneshot::channel();
        self.pending_approvals.lock().insert(request_id.clone(), tx);
        self.emit_event(DriverEvent::ApprovalRequested {
            turn_id: self.turn_id.clone(),
            request_id: request_id.clone(),
            kind: kind.to_string(),
            title: title.to_string(),
            detail: detail.to_string(),
            rule_key: rule_key.to_string(),
        });

        let approval_timeout = self.timeouts.approval;
        let (decision, reason) = tokio::select! {
            _ = self.wait_cancelled() => (DriverApprovalDecision::Deny, "cancelled"),
            res = tokio::time::timeout(approval_timeout, rx) => {
                match res {
                    Ok(Ok(d)) => (d, "user_decided"),
                    Ok(Err(_)) => (DriverApprovalDecision::Deny, "channel_dropped"),
                    Err(_) => (DriverApprovalDecision::Deny, "timeout"),
                }
            }
        };
        self.pending_approvals.lock().remove(&request_id);
        if decision == DriverApprovalDecision::AllowSession && !rule_key.is_empty() {
            self.session_allow_rules
                .write()
                .insert(rule_key.to_string());
        }
        tracing::info!(
            turn_id = %self.turn_id,
            request_id = %request_id,
            kind = %kind,
            decision = ?decision,
            reason,
            phase = "driver_approval",
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Resolved driver tool approval request"
        );
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_cancelled_does_not_falsely_cancel_when_sender_dropped() {
        let (tx, rx) = watch::channel(false);
        drop(tx);
        let (emit, _emit_rx) = mpsc::unbounded_channel();
        let mut ctx = DriverContext {
            turn_id: "t-1".into(),
            turn_idx: 1,
            permission_mode: DriverPermissionMode::Ask,
            emit,
            cancel_rx: rx,
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            session_allow_rules: Arc::new(RwLock::new(HashSet::new())),
            timeouts: DriverTimeouts::default(),
        };
        let timed_out = tokio::time::timeout(Duration::from_millis(30), ctx.wait_cancelled()).await;
        assert!(
            timed_out.is_err(),
            "dropping cancel_tx without sending true must NOT cancel active turn"
        );
    }

    #[test]
    fn driver_turn_request_fails_fast_on_missing_cwd_or_empty_prompt() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut req = DriverTurnRequest {
            turn_id: "turn-1".into(),
            turn_idx: 0,
            prompt: "   ".into(),
            cwd: tmp.path().to_path_buf(),
            provider_kind: CodingDriverKind::ClaudeCode,
            permission_mode: DriverPermissionMode::Ask,
            provider_session_id: None,
            model: None,
            executable_override: None,
            extra_args: vec![],
            workspace_path_for_event: String::new(),
            worktree_path_for_event: None,
            git_branch_for_event: None,
        };
        assert!(req.validate().expect_err("blank prompt").contains("Fix:"));

        req.prompt = "fix bug".into();
        req.cwd = tmp.path().join("no-such-dir");
        assert!(req.validate().expect_err("missing cwd").contains("cwd"));

        req.cwd = tmp.path().to_path_buf();
        req.provider_kind = CodingDriverKind::AcpCustom;
        assert!(
            req.validate()
                .expect_err("acp_custom without override")
                .contains("executable_override")
        );
    }
}
