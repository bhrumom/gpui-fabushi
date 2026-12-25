//! Live in-turn asynchronous tool approval gate (`LiveToolApprovalGate`).
//!
//! Mirrors `OriginApprovalGate`'s race-free `tokio::sync::Notify` + RAII cleanup pattern so
//! high-risk or approval-gated tools (`terminal`, `execute_code`, external `write_file`/`patch`,
//! `computer_exec`, `computer_use`, `computer_file`, `mcp_call`) immediately surface an
//! interactive `HermesEvent::ApprovalRequired` card in Desktop's `ToolPermissionDock` and
//! suspend cleanly until the user clicks Allow/Deny or replies "批准"/"拒绝" in chat.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{Notify, mpsc};

use super::HermesEvent;
use super::security::{
    ApprovalDecisionAction, ApprovalStatus, DetailedRiskAssessment, RiskAssessment,
};
use super::toolsets::{HermesInlineButton, HermesToolContext, HermesToolResult};

/// Default maximum time a live tool call waits for human interaction before falling back to
/// returning a pending approval result (still resolvable post-turn).
pub const DEFAULT_LIVE_APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Live metadata for an approval request currently awaiting human interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLiveToolApproval {
    pub approval_id: String,
    pub session_id: String,
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub tool_name: String,
    pub command: String,
    pub risk_level: String,
    pub reason: String,
    pub cwd: Option<String>,
    pub can_save: bool,
    pub created_at_ms: i64,
}

/// Resolution outcome for a suspended live tool approval waiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveApprovalOutcome {
    Approved(ApprovalDecisionAction),
    Denied { guidance: Option<String> },
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone)]
struct GateDecisionPayload {
    action: ApprovalDecisionAction,
    guidance: Option<String>,
}

#[derive(Debug)]
struct PendingLiveApprovalEntry {
    meta: PendingLiveToolApproval,
    notify: Arc<Notify>,
    decision: SyncMutex<Option<GateDecisionPayload>>,
}

struct PendingApprovalCleanupGuard<'a> {
    gate: &'a LiveToolApprovalGate,
    approval_id: String,
}

impl Drop for PendingApprovalCleanupGuard<'_> {
    fn drop(&mut self) {
        self.gate
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.approval_id);
    }
}

/// Shared coordinator for in-flight tool approvals across `HermesEngine` and `FabushiBotHost`.
#[derive(Debug)]
pub struct LiveToolApprovalGate {
    pending: SyncMutex<HashMap<String, Arc<PendingLiveApprovalEntry>>>,
    timeout: Duration,
}

impl Default for LiveToolApprovalGate {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveToolApprovalGate {
    pub fn new() -> Self {
        Self {
            pending: SyncMutex::new(HashMap::new()),
            timeout: DEFAULT_LIVE_APPROVAL_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn list_pending(
        &self,
        session_id: Option<&str>,
        chat_id: Option<i64>,
    ) -> Vec<PendingLiveToolApproval> {
        let mut out: Vec<PendingLiveToolApproval> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|e| {
                let sess_ok = session_id.is_none_or(|sid| e.meta.session_id == sid);
                let chat_ok = chat_id.is_none_or(|cid| e.meta.chat_id == Some(cid));
                sess_ok && chat_ok
            })
            .map(|e| e.meta.clone())
            .collect();
        out.sort_by_key(|m| m.created_at_ms);
        out
    }

    pub fn has_pending(&self, session_id: Option<&str>, chat_id: Option<i64>) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|e| {
                let sess_ok = session_id.is_none_or(|sid| e.meta.session_id == sid);
                let chat_ok = chat_id.is_none_or(|cid| e.meta.chat_id == Some(cid));
                sess_ok && chat_ok
            })
    }

    pub fn contains_approval_id(&self, approval_id: &str) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(approval_id)
    }

    /// Suspends the calling tool task on `tokio::sync::Notify` after emitting
    /// `HermesEvent::ApprovalRequired` onto `event_tx`.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_and_wait(
        &self,
        meta: PendingLiveToolApproval,
        buttons: Vec<HermesInlineButton>,
        event_tx: &mpsc::Sender<HermesEvent>,
        cancellation: Option<&Arc<AtomicBool>>,
        parent_cancellations: &[Arc<AtomicBool>],
    ) -> LiveApprovalOutcome {
        let is_cancelled = || {
            cancellation.is_some_and(|c| c.load(Ordering::SeqCst))
                || parent_cancellations.iter().any(|c| c.load(Ordering::SeqCst))
        };
        if is_cancelled() {
            return LiveApprovalOutcome::Cancelled;
        }

        let approval_id = meta.approval_id.clone();
        let entry = Arc::new(PendingLiveApprovalEntry {
            meta: meta.clone(),
            notify: Arc::new(Notify::new()),
            decision: SyncMutex::new(None),
        });
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(approval_id.clone(), Arc::clone(&entry));
        let _cleanup = PendingApprovalCleanupGuard {
            gate: self,
            approval_id: approval_id.clone(),
        };

        let _ = event_tx
            .send(HermesEvent::ApprovalRequired {
                approval_id: meta.approval_id.clone(),
                session_id: meta.session_id.clone(),
                tool_name: meta.tool_name.clone(),
                command: meta.command.clone(),
                risk_level: meta.risk_level.clone(),
                reason: meta.reason.clone(),
                buttons,
            })
            .await;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let notified = entry.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let cancel_notified = super::cancel_signal_notify().notified();
            tokio::pin!(cancel_notified);
            cancel_notified.as_mut().enable();

            if let Some(payload) = entry.decision.lock().unwrap_or_else(|e| e.into_inner()).clone()
            {
                return match payload.action {
                    ApprovalDecisionAction::Deny => LiveApprovalOutcome::Denied {
                        guidance: payload.guidance,
                    },
                    other => LiveApprovalOutcome::Approved(other),
                };
            }
            if is_cancelled() {
                return LiveApprovalOutcome::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return LiveApprovalOutcome::TimedOut;
            }
            tokio::select! {
                _ = notified => {}
                _ = cancel_notified => {}
                _ = tokio::time::sleep(remaining) => {
                    if let Some(payload) = entry.decision.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                        return match payload.action {
                            ApprovalDecisionAction::Deny => LiveApprovalOutcome::Denied {
                                guidance: payload.guidance,
                            },
                            other => LiveApprovalOutcome::Approved(other),
                        };
                    }
                    return LiveApprovalOutcome::TimedOut;
                }
            }
        }
    }

    /// Resolves a specific pending live approval by `approval_id` and immediately wakes its task.
    pub fn resolve(
        &self,
        approval_id: &str,
        action: ApprovalDecisionAction,
        guidance: Option<String>,
    ) -> Result<PendingLiveToolApproval, String> {
        let entry = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(approval_id)
            .cloned()
            .ok_or_else(|| format!("Live tool approval '{approval_id}' not found"))?;
        let effective_action = if !entry.meta.can_save
            && matches!(
                action,
                ApprovalDecisionAction::ApprovePermanent | ApprovalDecisionAction::ApproveSession
            ) {
            ApprovalDecisionAction::ApproveOnce
        } else {
            action
        };
        {
            let mut slot = entry.decision.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                return Err(format!("Live tool approval '{approval_id}' already decided"));
            }
            *slot = Some(GateDecisionPayload {
                action: effective_action,
                guidance,
            });
        }
        entry.notify.notify_waiters();
        Ok(entry.meta.clone())
    }

    /// Resolves the most recent pending live approval matching `session_id` / `chat_id`.
    pub fn resolve_latest(
        &self,
        session_id: Option<&str>,
        chat_id: Option<i64>,
        action: ApprovalDecisionAction,
        guidance: Option<String>,
    ) -> Option<PendingLiveToolApproval> {
        let latest_id = {
            let guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .values()
                .filter(|e| {
                    let sess_ok = session_id.is_none_or(|sid| e.meta.session_id == sid);
                    let chat_ok = chat_id.is_none_or(|cid| e.meta.chat_id == Some(cid));
                    sess_ok && chat_ok
                })
                .max_by_key(|e| e.meta.created_at_ms)
                .map(|e| e.meta.approval_id.clone())
        }?;
        self.resolve(&latest_id, action, guidance).ok()
    }
}

/// Security floor determining whether an approval card may offer "Always Allow" (`can_save`).
///
/// Strictly forbids saving permanent/session rules for dangerous commands, privilege escalation
/// (`sudo`, `pkexec`, `doas`, macOS `with administrator privileges`), or raw shell/interpreter
/// executions so `ApproveOnce` remains value-bound single-use.
pub fn can_save_approval_permanently(
    tool_name: &str,
    command: &str,
    detailed: &DetailedRiskAssessment,
) -> bool {
    if matches!(detailed.assessment, RiskAssessment::Dangerous { .. }) {
        return false;
    }
    if matches!(
        detailed.rule_id.as_deref(),
        Some("caution_privilege_escalation" | "caution_file_delete" | "caution_git_reset_hard")
    ) {
        return false;
    }
    let tool_lower = tool_name.trim().to_ascii_lowercase();
    if matches!(tool_lower.as_str(), "terminal" | "execute_code" | "computer_exec") {
        let cmd_lower = command.trim().to_ascii_lowercase();
        if cmd_lower.contains("sudo")
            || cmd_lower.contains("pkexec")
            || cmd_lower.contains("doas")
            || cmd_lower.contains("administrator privileges")
            || cmd_lower.starts_with("bash")
            || cmd_lower.starts_with("sh ")
            || cmd_lower.starts_with("zsh")
            || cmd_lower.starts_with("python")
            || cmd_lower.starts_with("osascript")
        {
            return false;
        }
    }
    true
}

/// Unified pre-execution approval gate shared by `terminal`, `execute_code`, external file writes,
/// `computer_exec`, `computer_use`, `computer_file`, and `mcp_call`.
///
/// Returns:
/// - `Ok(None)`: execution is authorized and may proceed immediately.
/// - `Ok(Some(prompt_res))`: non-interactive or timed-out fallback result carrying inline buttons.
/// - `Err(denied_msg)`: explicitly denied by policy, user, or turn cancellation.
pub async fn require_live_tool_approval(
    tool_name: &str,
    command_text: &str,
    detailed: &DetailedRiskAssessment,
    cwd: Option<&str>,
    ctx: &HermesToolContext,
) -> Result<Option<HermesToolResult>, String> {
    let check_res = {
        let mut sec = ctx
            .security
            .write()
            .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
        match sec
            .approvals
            .check_execution(&ctx.session_id, tool_name, command_text, detailed)
        {
            Ok(true) => Ok(None),
            Ok(false) => {
                let pending =
                    sec.approvals
                        .enqueue(&ctx.session_id, tool_name, command_text, detailed);
                if let Some(cb) = &ctx.approval_callback {
                    if let Some(action) = cb(&pending) {
                        let decided = sec.approvals.decide(&pending.id, action, "callback")?;
                        if !matches!(decided.status, ApprovalStatus::Denied) {
                            if matches!(action, ApprovalDecisionAction::ApproveOnce) {
                                let _ = sec.approvals.consume_single_use_grant_for_exact_command(
                                    &ctx.session_id,
                                    tool_name,
                                    command_text,
                                );
                            }
                            return Ok(None);
                        }
                        return Err(format!(
                            "Command denied by approval callback: {}",
                            pending.reason
                        ));
                    }
                }
                Ok(Some(pending))
            }
            Err(denied) => Err(denied),
        }
    }?;

    let Some(pending) = check_res else {
        return Ok(None);
    };

    if let Some(bridge) = &ctx.state_bridge {
        let _ = bridge.record_approval(pending.clone()).await;
    }

    let can_save = can_save_approval_permanently(tool_name, command_text, detailed);
    let mut buttons = vec![
        HermesInlineButton {
            label: "Approve Once".into(),
            callback_data: format!("/approve {}", pending.id),
        },
        HermesInlineButton {
            label: "Deny".into(),
            callback_data: format!("/deny {}", pending.id),
        },
    ];
    if can_save {
        buttons.push(HermesInlineButton {
            label: "Always Allow".into(),
            callback_data: format!("/approve permanent {}", pending.id),
        });
    }

    if let (Some(gate), Some(event_tx)) = (&ctx.live_approval_gate, &ctx.event_tx) {
        let meta = PendingLiveToolApproval {
            approval_id: pending.id.clone(),
            session_id: pending.session_id.clone(),
            chat_id: ctx.chat_id,
            bot_id: ctx.bot_id,
            tool_name: pending.tool_name.clone(),
            command: pending.command.clone(),
            risk_level: if can_save {
                pending.risk_level.clone()
            } else {
                format!("{}:no_save", pending.risk_level)
            },
            reason: pending.reason.clone(),
            cwd: cwd.map(ToString::to_string),
            can_save,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        match gate
            .request_and_wait(
                meta,
                buttons.clone(),
                event_tx,
                Some(&ctx.cancellation),
                &ctx.parent_cancellations,
            )
            .await
        {
            LiveApprovalOutcome::Approved(action) => {
                if let Ok(mut sec) = ctx.security.write() {
                    let effective_action = if !can_save
                        && matches!(
                            action,
                            ApprovalDecisionAction::ApprovePermanent
                                | ApprovalDecisionAction::ApproveSession
                        ) {
                        ApprovalDecisionAction::ApproveOnce
                    } else {
                        action
                    };
                    let _ = sec.approvals.decide(&pending.id, effective_action, "user");
                    if matches!(effective_action, ApprovalDecisionAction::ApproveOnce) {
                        let _ = sec.approvals.consume_single_use_grant_for_exact_command(
                            &ctx.session_id,
                            tool_name,
                            command_text,
                        );
                    }
                }
                return Ok(None);
            }
            LiveApprovalOutcome::Denied { guidance } => {
                if let Ok(mut sec) = ctx.security.write() {
                    let _ = sec
                        .approvals
                        .decide(&pending.id, ApprovalDecisionAction::Deny, "user");
                }
                let guide_suffix = guidance
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|g| format!(" (user guidance: {g})"))
                    .unwrap_or_default();
                return Err(format!(
                    "User denied '{}' [{}]: {}{}",
                    tool_name, pending.id, pending.reason, guide_suffix
                ));
            }
            LiveApprovalOutcome::Cancelled => {
                if let Ok(mut sec) = ctx.security.write() {
                    let _ = sec
                        .approvals
                        .decide(&pending.id, ApprovalDecisionAction::Deny, "cancelled");
                }
                return Err(format!(
                    "Approval '{}' cancelled because the active turn was cancelled",
                    pending.id
                ));
            }
            LiveApprovalOutcome::TimedOut => {
                // Fall through to returning the standard pending approval prompt with inline buttons.
            }
        }
    } else if let Some(event_tx) = &ctx.event_tx {
        let _ = event_tx
            .send(HermesEvent::ApprovalRequired {
                approval_id: pending.id.clone(),
                session_id: pending.session_id.clone(),
                tool_name: pending.tool_name.clone(),
                command: pending.command.clone(),
                risk_level: if can_save {
                    pending.risk_level.clone()
                } else {
                    format!("{}:no_save", pending.risk_level)
                },
                reason: pending.reason.clone(),
                buttons: buttons.clone(),
            })
            .await;
    }

    Ok(Some(
        HermesToolResult::err(
            tool_name,
            format!(
                "Approval required ({}) [{}]: {}",
                pending.risk_level, pending.id, pending.reason
            ),
        )
        .with_inline_buttons(buttons),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hermes::security::evaluate_command_risk_detailed;

    #[tokio::test]
    async fn live_tool_approval_gate_emits_event_and_unblocks_on_approve_once() {
        let gate = Arc::new(LiveToolApprovalGate::new().with_timeout(Duration::from_secs(5)));
        let (tx, mut rx) = mpsc::channel(8);
        let ws = tempfile::tempdir().expect("tempdir");
        let mut ctx = HermesToolContext::new(ws.path());
        ctx.session_id = "sess-live-1".into();
        ctx.chat_id = Some(42);
        ctx.live_approval_gate = Some(Arc::clone(&gate));
        ctx.event_tx = Some(tx);

        let cmd = "sudo tcpdump -i en0 -c 5 udp port 9999";
        let detailed = evaluate_command_risk_detailed(cmd);
        assert!(!can_save_approval_permanently("terminal", cmd, &detailed));

        let gate_bg = Arc::clone(&gate);
        let resolver = tokio::spawn(async move {
            let ev = rx.recv().await.expect("expected ApprovalRequired event");
            match ev {
                HermesEvent::ApprovalRequired {
                    approval_id,
                    tool_name,
                    command,
                    ..
                } => {
                    assert_eq!(tool_name, "terminal");
                    assert_eq!(command, cmd);
                    let meta = gate_bg
                        .resolve(&approval_id, ApprovalDecisionAction::ApproveOnce, None)
                        .expect("resolve live approval");
                    assert!(!meta.can_save);
                    approval_id
                }
                other => panic!("expected ApprovalRequired, got {other:?}"),
            }
        });

        let outcome = require_live_tool_approval("terminal", cmd, &detailed, None, &ctx)
            .await
            .expect("approved tool must proceed");
        assert!(outcome.is_none(), "approved tool must return Ok(None)");
        let resolved_id = resolver.await.expect("resolver join");
        assert!(!gate.contains_approval_id(&resolved_id));

        // Single-use ApproveOnce grant MUST already be atomically consumed so re-running requires
        // a brand-new approval!
        let mut sec = ctx.security.write().unwrap();
        let replay = sec
            .approvals
            .check_execution(&ctx.session_id, "terminal", cmd, &detailed)
            .expect("check replay");
        assert!(
            !replay,
            "ApproveOnce grant must be atomically consumed after live execution"
        );
    }

    #[tokio::test]
    async fn live_tool_approval_gate_propagates_denial_and_guidance() {
        let gate = Arc::new(LiveToolApprovalGate::new().with_timeout(Duration::from_secs(5)));
        let (tx, mut rx) = mpsc::channel(8);
        let ws = tempfile::tempdir().expect("tempdir");
        let mut ctx = HermesToolContext::new(ws.path());
        ctx.session_id = "sess-live-2".into();
        ctx.chat_id = Some(99);
        ctx.live_approval_gate = Some(Arc::clone(&gate));
        ctx.event_tx = Some(tx);

        let cmd = "rm -rf ./tmp_out";
        let detailed = evaluate_command_risk_detailed(cmd);

        let gate_bg = Arc::clone(&gate);
        tokio::spawn(async move {
            let _ = rx.recv().await.expect("ApprovalRequired");
            gate_bg
                .resolve_latest(
                    Some("sess-live-2"),
                    Some(99),
                    ApprovalDecisionAction::Deny,
                    Some("Only list files first".into()),
                )
                .expect("resolve latest deny");
        });

        let err = require_live_tool_approval("terminal", cmd, &detailed, None, &ctx)
            .await
            .expect_err("denied approval must error");
        assert!(err.contains("User denied"));
        assert!(err.contains("Only list files first"));
    }

    #[test]
    fn bot_runtime_policy_enforces_workspace_ask_full_and_folder_rules() {
        use fabushi_harness::security::{BotAccessLevel, BotRuntimePolicy};

        let root = tempfile::tempdir().expect("tempdir");
        let ws = root.path().join("workspace");
        let extra = root.path().join("extra_docs");
        let excluded = ws.join("private_secrets");
        let external = root.path().join("external_dir");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::create_dir_all(&excluded).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let mut sec = crate::hermes::security::SecurityEngine::new(&ws);

        // 1. Workspace mode: writes confined to workspace + additional_folders; reads outside allowed unless excluded.
        let ws_policy = BotRuntimePolicy {
            access_level: BotAccessLevel::Workspace,
            additional_folders: vec![extra.display().to_string()],
            excluded_folders: vec![excluded.display().to_string()],
            ..Default::default()
        };
        sec.apply_bot_runtime_policy(&ws, &ws_policy, true);
        assert!(sec.validate_path(&ws.join("ok.txt")).is_ok());
        assert!(sec.validate_path(&extra.join("shared.txt")).is_ok());
        assert!(sec.validate_read_path(&extra.join("shared.txt")).is_ok());
        assert!(sec.validate_path(&external.join("outside.txt")).is_err());
        assert!(sec.validate_read_path(&external.join("outside.txt")).is_ok());
        assert!(sec.validate_path(&excluded.join("key.txt")).is_err());
        assert!(sec.validate_read_path(&excluded.join("key.txt")).is_err());

        // 2. Ask mode: external writes allowed by TIR path check but require live approval; excluded still blocked.
        let ask_policy = BotRuntimePolicy {
            access_level: BotAccessLevel::Ask,
            additional_folders: vec![extra.display().to_string()],
            excluded_folders: vec![excluded.display().to_string()],
            ..Default::default()
        };
        sec.apply_bot_runtime_policy(&ws, &ask_policy, true);
        let ext_file = sec
            .validate_path(&external.join("note.txt"))
            .expect("Ask mode permits external path resolution");
        assert!(
            sec.requires_approval_for_write_path(&ext_file),
            "Ask mode must require approval for writes outside workspace + additional_folders"
        );
        let ws_file = sec.validate_path(&ws.join("inside.txt")).unwrap();
        assert!(!sec.requires_approval_for_write_path(&ws_file));
        let extra_file = sec.validate_path(&extra.join("shared.txt")).unwrap();
        assert!(!sec.requires_approval_for_write_path(&extra_file));
        assert!(sec.validate_path(&excluded.join("key.txt")).is_err());

        // 3. Full mode: external writes do not prompt, but excluded_folders stay blocked.
        let full_policy = BotRuntimePolicy {
            access_level: BotAccessLevel::Full,
            excluded_folders: vec![excluded.display().to_string()],
            ..Default::default()
        };
        sec.apply_bot_runtime_policy(&ws, &full_policy, true);
        let ext_file2 = sec.validate_path(&external.join("auto.txt")).unwrap();
        assert!(!sec.requires_approval_for_write_path(&ext_file2));
        assert!(sec.validate_path(&excluded.join("key.txt")).is_err());
    }

    #[tokio::test]
    async fn bot_runtime_policy_enforces_computer_use_and_local_scripts_toggles() {
        use crate::hermes::toolsets::HermesToolExecutor;
        use serde_json::json;

        let ws = tempfile::tempdir().expect("tempdir");
        let mut ctx = HermesToolContext::new(ws.path());
        ctx.computer_use_enabled = false;
        ctx.allow_local_scripts = false;

        // Computer Use OFF must fail closed on computer tools.
        let cua_res = HermesToolExecutor::execute("computer_screen", json!({}), &ctx).await;
        assert!(!cua_res.success);
        assert!(
            cua_res
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Computer Use is turned off"),
            "unexpected error: {:?}",
            cua_res.error
        );

        // Local Scripts OFF must fail closed on subprocess execute_code and workflow runs,
        // while allowing pure-Rust expr math and read-only workflow listing.
        let py_res = HermesToolExecutor::execute(
            "execute_code",
            json!({ "language": "python3", "code": "print(1)" }),
            &ctx,
        )
        .await;
        assert!(!py_res.success);
        assert!(
            py_res
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Local Scripts"),
            "unexpected error: {:?}",
            py_res.error
        );

        let expr_res = HermesToolExecutor::execute(
            "execute_code",
            json!({ "language": "expr", "code": "2 + 3" }),
            &ctx,
        )
        .await;
        assert!(
            expr_res.success,
            "pure-Rust expr should still work: {:?}",
            expr_res.error
        );

        let wf_run = HermesToolExecutor::execute(
            "workflow_manage",
            json!({ "action": "run", "workflow_id": "wf1" }),
            &ctx,
        )
        .await;
        assert!(!wf_run.success);
        assert!(wf_run.error.as_deref().unwrap_or("").contains("Local Scripts"));

        let replay = HermesToolExecutor::execute(
            "replay_browser_script_app",
            json!({ "app_id": "a1" }),
            &ctx,
        )
        .await;
        assert!(!replay.success);
        assert!(replay.error.as_deref().unwrap_or("").contains("Local Scripts"));
    }
}

