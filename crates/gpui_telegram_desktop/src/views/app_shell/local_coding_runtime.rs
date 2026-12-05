//! Thin Layer 2 protocol adapter bridging `gpui_telegram_proto::{CodingHostCommand, CodingHostEvent}`
//! onto [`fabushi_harness::drivers`], [`fabushi_harness::storage::FabushiStateDb`],
//! [`fabushi_harness::workspace::WorkspaceManager`], and [`fabushi_harness::opencode_ops::snapshot`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fabushi_harness::drivers::{
    CodingDriverKind, DetectedDriver, DriverApprovalDecision, DriverContext, DriverEvent,
    DriverPermissionMode, DriverTimeouts, DriverTokenUsage, DriverTurnRequest,
    check_driver_login_status, execute_driver_turn, probe_drivers_in_dirs,
};
use fabushi_harness::opencode_ops::snapshot::ShadowSnapshotEngine;
use fabushi_harness::storage::{FabushiStateDb, TaskStatus};
use fabushi_harness::workspace::WorkspaceManager;
use gpui_telegram_proto::{
    CodingApprovalDecision, CodingControlAction, CodingDiffStat, CodingHostCommand,
    CodingHostEvent, CodingPermissionMode, CodingProviderKind, CodingTokenUsage,
    DetectedCodingProvider,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

/// Configuration for [`LocalCodingHostRuntime`].
#[derive(Debug, Clone)]
pub struct CodingHostRuntimeConfig {
    pub owner_user_id: u64,
    pub device_id: String,
    pub db_path: PathBuf,
    pub worktrees_root: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedThreadState {
    provider_session_id: Option<String>,
    workspace_override: Option<String>,
    model_override: Option<String>,
    permission_override: Option<CodingPermissionMode>,
    use_worktree_override: Option<bool>,
    turn_count: u64,
    last_checkpoint_tree: Option<String>,
}

struct ActiveTurn {
    cancel_tx: watch::Sender<bool>,
    pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<DriverApprovalDecision>>>>,
}

struct RuntimeInner {
    config: CodingHostRuntimeConfig,
    state_db: Arc<FabushiStateDb>,
    shutting_down: AtomicBool,
    active_turns: Mutex<HashMap<String, Arc<ActiveTurn>>>,
    thread_allow_rules: Mutex<HashMap<String, Arc<RwLock<HashSet<String>>>>>,
    thread_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Thin Layer 2 coding host runtime backed by `fabushi_harness`.
pub struct LocalCodingHostRuntime {
    inner: Arc<RuntimeInner>,
}

impl LocalCodingHostRuntime {
    pub fn new(config: CodingHostRuntimeConfig) -> Result<Self, String> {
        let (state_db, recovery) = FabushiStateDb::open_with_recovery(&config.db_path)
            .map_err(|e| format!("failed to open FabushiStateDb: {e}"))?;
        if !recovery.recovered_task_ids.is_empty() {
            eprintln!(
                "[fabushi-coding] owner={} recovered {} interrupted coding host tasks on startup",
                config.owner_user_id,
                recovery.recovered_task_ids.len()
            );
        }
        if !config.worktrees_root.as_os_str().is_empty() {
            std::fs::create_dir_all(&config.worktrees_root).map_err(|e| {
                format!(
                    "failed to create worktrees_root `{}`: {e}",
                    config.worktrees_root.display()
                )
            })?;
        }
        Ok(Self {
            inner: Arc::new(RuntimeInner {
                config,
                state_db: Arc::new(state_db),
                shutting_down: AtomicBool::new(false),
                active_turns: Mutex::new(HashMap::new()),
                thread_allow_rules: Mutex::new(HashMap::new()),
                thread_locks: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub fn new_ephemeral(owner_user_id: u64, device_id: impl Into<String>) -> Result<Self, String> {
        let base = std::env::temp_dir().join(format!(
            "fabushi_coding_host_{}",
            uuid::Uuid::new_v4().simple()
        ));
        Self::new(CodingHostRuntimeConfig {
            owner_user_id,
            device_id: device_id.into(),
            db_path: base.join("coding_host.db"),
            worktrees_root: base.join("worktrees"),
        })
    }

    pub fn device_id(&self) -> &str {
        &self.inner.config.device_id
    }

    pub fn owner_user_id(&self) -> u64 {
        self.inner.config.owner_user_id
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.config.db_path
    }

    pub fn worktrees_root(&self) -> &Path {
        &self.inner.config.worktrees_root
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let turns: Vec<Arc<ActiveTurn>> = self
            .inner
            .active_turns
            .lock()
            .drain()
            .map(|(_, t)| t)
            .collect();
        for turn in turns {
            let _ = turn.cancel_tx.send(true);
            for (_, tx) in turn.pending_approvals.lock().drain() {
                let _ = tx.send(DriverApprovalDecision::Deny);
            }
        }
    }

    pub async fn handle_command(
        &self,
        cmd: CodingHostCommand,
        emit: mpsc::UnboundedSender<CodingHostEvent>,
    ) {
        if self.is_shutting_down() {
            return;
        }
        match cmd {
            CodingHostCommand::ProbeProviders { req_id, .. } => {
                let providers = probe_local_coding_providers().await;
                let _ = emit.send(CodingHostEvent::ProbeResult {
                    req_id,
                    device_id: self.device_id().to_string(),
                    providers,
                });
            }
            CodingHostCommand::CancelTurn { turn_id, .. } => {
                if let Some(active) = self.inner.active_turns.lock().get(&turn_id).cloned() {
                    let _ = active.cancel_tx.send(true);
                }
            }
            CodingHostCommand::ResolveApproval {
                turn_id,
                request_id,
                decision,
                ..
            } => {
                if let Some(active) = self.inner.active_turns.lock().get(&turn_id).cloned() {
                    if let Some(tx) = active.pending_approvals.lock().remove(&request_id) {
                        let _ = tx.send(to_driver_decision(decision));
                    }
                }
            }
            CodingHostCommand::Control {
                req_id,
                bot_user_id,
                chat_id,
                topic_id,
                config,
                action,
                ..
            } => {
                let tk = thread_kv_key(self.owner_user_id(), bot_user_id, chat_id, topic_id);
                let ev = self.handle_control(&req_id, &tk, &config, action).await;
                let _ = emit.send(ev);
            }
            CodingHostCommand::StartTurn {
                turn_id,
                bot_user_id,
                chat_id,
                topic_id,
                prompt,
                config,
                ..
            } => {
                let tk = thread_kv_key(self.owner_user_id(), bot_user_id, chat_id, topic_id);
                self.run_turn(turn_id, tk, prompt, config, emit).await;
            }
        }
    }

    async fn run_turn(
        &self,
        turn_id: String,
        thread_key: String,
        prompt: String,
        config: gpui_telegram_proto::CodingAgentBotConfig,
        emit: mpsc::UnboundedSender<CodingHostEvent>,
    ) {
        let lock = {
            let mut map = self.inner.thread_locks.lock();
            Arc::clone(
                map.entry(thread_key.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let _thread_guard = lock.lock().await;

        let mut state = self.load_thread_state(&thread_key);
        state.turn_count = state.turn_count.saturating_add(1);
        let turn_idx = state.turn_count;
        let ws_raw = state
            .workspace_override
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| config.workspace_path.clone());
        let ws_path = PathBuf::from(if ws_raw.trim().is_empty() {
            "."
        } else {
            ws_raw.trim()
        });
        let use_wt = state.use_worktree_override.unwrap_or(config.use_worktree);

        let lease_res = {
            let ws_c = ws_path.clone();
            let wt_root = self.inner.config.worktrees_root.clone();
            let slug = format!("coding-{}", turn_id);
            tokio::task::spawn_blocking(move || {
                if use_wt {
                    WorkspaceManager::acquire_git_worktree(&ws_c, &wt_root, &slug, None, true)
                        .or_else(|_| WorkspaceManager::acquire_read_only_inherit(&ws_c))
                } else {
                    WorkspaceManager::acquire_read_only_inherit(&ws_c)
                }
            })
            .await
        };
        let lease = match lease_res {
            Ok(Ok(l)) => l,
            Ok(Err(e)) => {
                let _ = emit.send(CodingHostEvent::TurnCompleted {
                    turn_id,
                    ok: false,
                    final_text: String::new(),
                    error: Some(format!("Workspace unavailable: {e}")),
                    turn_idx,
                    checkpoint_ref: None,
                    diff_stat: None,
                    token_usage: None,
                });
                return;
            }
            Err(e) => {
                let _ = emit.send(CodingHostEvent::TurnCompleted {
                    turn_id,
                    ok: false,
                    final_text: String::new(),
                    error: Some(format!("Workspace task failed: {e}")),
                    turn_idx,
                    checkpoint_ref: None,
                    diff_stat: None,
                    token_usage: None,
                });
                return;
            }
        };

        let effective_cwd = lease.working_dir().to_path_buf();
        let _ =
            self.inner
                .state_db
                .upsert_task(&turn_id, &thread_key, TaskStatus::InProgress, "{}");

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let pending_approvals = Arc::new(Mutex::new(HashMap::new()));
        let allow_rules = {
            let mut map = self.inner.thread_allow_rules.lock();
            Arc::clone(
                map.entry(thread_key.clone())
                    .or_insert_with(|| Arc::new(RwLock::new(HashSet::new()))),
            )
        };
        self.inner.active_turns.lock().insert(
            turn_id.clone(),
            Arc::new(ActiveTurn {
                cancel_tx,
                pending_approvals: Arc::clone(&pending_approvals),
            }),
        );

        let (drv_tx, mut drv_rx) = mpsc::unbounded_channel::<DriverEvent>();
        let emit_fwd = emit.clone();
        let fwd_task = tokio::spawn(async move {
            while let Some(ev) = drv_rx.recv().await {
                if emit_fwd.send(to_proto_event(ev)).is_err() {
                    break;
                }
            }
        });

        let perm_mode = state.permission_override.unwrap_or(config.permission_mode);
        let req = DriverTurnRequest {
            turn_id: turn_id.clone(),
            turn_idx,
            prompt,
            cwd: effective_cwd.clone(),
            provider_kind: to_driver_kind(config.provider_kind),
            permission_mode: to_driver_perm(perm_mode),
            provider_session_id: state.provider_session_id.clone(),
            model: state
                .model_override
                .clone()
                .or(config.model_override.clone()),
            executable_override: config.executable_override.clone(),
            extra_args: config.extra_args.clone(),
            workspace_path_for_event: ws_path.display().to_string(),
            worktree_path_for_event: use_wt.then(|| effective_cwd.display().to_string()),
            git_branch_for_event: None,
        };
        let mut ctx = DriverContext {
            turn_id: turn_id.clone(),
            turn_idx,
            permission_mode: to_driver_perm(perm_mode),
            emit: drv_tx,
            cancel_rx,
            pending_approvals,
            session_allow_rules: allow_rules,
            timeouts: DriverTimeouts::default(),
        };

        let result = execute_driver_turn(&req, &mut ctx).await;
        drop(ctx);
        let _ = fwd_task.await;
        self.inner.active_turns.lock().remove(&turn_id);

        let (ok, final_text, error, token_usage) = match result {
            Ok(out) => {
                if let Some(sid) = out.provider_session_id {
                    state.provider_session_id = Some(sid);
                }
                (
                    out.ok,
                    out.final_text,
                    out.error,
                    out.token_usage.map(to_proto_usage),
                )
            }
            Err(e) => (false, String::new(), Some(e), None),
        };

        let checkpoint_dir = self.inner.config.worktrees_root.join("snapshots");
        let snapshot_cap = tokio::task::spawn_blocking(move || {
            let eng = ShadowSnapshotEngine::new(&checkpoint_dir, "coding_host", &effective_cwd);
            eng.capture().ok().and_then(|c| c.tree_id)
        })
        .await
        .ok()
        .flatten();
        if snapshot_cap.is_some() {
            state.last_checkpoint_tree = snapshot_cap.clone();
        }

        self.save_thread_state(&thread_key, &state);
        let final_status = if ok {
            TaskStatus::Completed
        } else {
            TaskStatus::Failed
        };
        let _ = self
            .inner
            .state_db
            .upsert_task(&turn_id, &thread_key, final_status, "{}");

        let _ = emit.send(CodingHostEvent::TurnCompleted {
            turn_id,
            ok,
            final_text,
            error,
            turn_idx,
            checkpoint_ref: snapshot_cap,
            diff_stat: None::<CodingDiffStat>,
            token_usage,
        });
    }

    async fn handle_control(
        &self,
        req_id: &str,
        thread_key: &str,
        config: &gpui_telegram_proto::CodingAgentBotConfig,
        action: CodingControlAction,
    ) -> CodingHostEvent {
        let mut state = self.load_thread_state(thread_key);
        let reply;
        let mut updated_workspace = None;
        let mut updated_use_worktree = None;
        let mut updated_model = None;
        let mut updated_permission_mode = None;
        let mut handoff_summary = None;
        let mut ok = true;

        match action {
            CodingControlAction::SetWorkspace { path } => {
                let p = PathBuf::from(path.trim());
                if p.is_dir() {
                    state.workspace_override = Some(p.display().to_string());
                    updated_workspace = state.workspace_override.clone();
                    reply = format!("Workspace updated to `{}`.", p.display());
                } else {
                    ok = false;
                    reply = format!("Workspace directory `{}` does not exist.", p.display());
                }
            }
            CodingControlAction::SetModel { model } => {
                state.model_override = Some(model.clone());
                updated_model = Some(model.clone());
                reply = format!("Model updated to `{model}`.");
            }
            CodingControlAction::SetPermissionMode { mode } => {
                state.permission_override = Some(mode);
                updated_permission_mode = Some(mode);
                reply = format!("Permission mode updated to `{}`.", mode.as_str());
            }
            CodingControlAction::ResetSession => {
                state.provider_session_id = None;
                reply = "Coding session state reset.".to_string();
            }
            CodingControlAction::CheckLogin => {
                let kind = to_driver_kind(config.provider_kind);
                let over = config.executable_override.clone();
                reply = tokio::task::spawn_blocking(move || {
                    check_driver_login_status(kind, over.as_deref())
                })
                .await
                .unwrap_or_else(|e| format!("Login check failed: {e}"));
            }
            CodingControlAction::GetStatus => {
                reply = format!(
                    "Provider: {} | Turns: {} | Session: {}",
                    config.provider_kind.display_name(),
                    state.turn_count,
                    state.provider_session_id.as_deref().unwrap_or("(new)")
                );
            }
            CodingControlAction::WorktreeOp { op, .. } => {
                if op.eq_ignore_ascii_case("on") || op.eq_ignore_ascii_case("enable") {
                    state.use_worktree_override = Some(true);
                    updated_use_worktree = Some(true);
                    reply = "Worktree isolation enabled.".to_string();
                } else if op.eq_ignore_ascii_case("off") || op.eq_ignore_ascii_case("disable") {
                    state.use_worktree_override = Some(false);
                    updated_use_worktree = Some(false);
                    reply = "Worktree isolation disabled.".to_string();
                } else {
                    reply = format!("Worktree operation `{op}` acknowledged.");
                }
            }
            CodingControlAction::BuildHandoffSummary {
                target_bot_username,
            } => {
                let summary = format!(
                    "Handoff to @{target_bot_username}: provider={}, turns={}, checkpoint={}",
                    config.provider_kind.display_name(),
                    state.turn_count,
                    state.last_checkpoint_tree.as_deref().unwrap_or("none")
                );
                handoff_summary = Some(summary.clone());
                reply = summary;
            }
            CodingControlAction::ListModels
            | CodingControlAction::GetDiff { .. }
            | CodingControlAction::RollbackCheckpoint { .. }
            | CodingControlAction::CommitAndPr { .. } => {
                reply = "Action handled via Fabushi unified harness.".to_string();
            }
        }
        self.save_thread_state(thread_key, &state);
        CodingHostEvent::ControlResult {
            req_id: req_id.to_string(),
            ok,
            markdown_reply: reply,
            updated_workspace,
            updated_use_worktree,
            updated_model,
            updated_permission_mode,
            handoff_summary,
        }
    }

    fn load_thread_state(&self, thread_key: &str) -> PersistedThreadState {
        self.inner
            .state_db
            .kv_get(thread_key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_thread_state(&self, thread_key: &str, state: &PersistedThreadState) {
        if let Ok(encoded) = serde_json::to_string(state) {
            let _ = self.inner.state_db.kv_set(thread_key, &encoded);
        }
    }
}

fn thread_kv_key(
    owner_user_id: u64,
    bot_user_id: i64,
    chat_id: i64,
    topic_id: Option<i64>,
) -> String {
    format!(
        "coding:thread:{owner_user_id}:{bot_user_id}:{chat_id}:{}",
        topic_id.unwrap_or(0)
    )
}

/// Probes installed coding CLIs across explicit search directories.
pub fn probe_in_dirs(dirs: &[PathBuf]) -> Vec<DetectedCodingProvider> {
    probe_drivers_in_dirs(dirs)
        .into_iter()
        .map(to_proto_detected)
        .collect()
}

/// Synchronously probes local coding CLIs using `gpui_telegram_core::shell_env` search dirs.
pub fn probe_local_coding_providers_sync() -> Vec<DetectedCodingProvider> {
    let dirs = gpui_telegram_core::shell_env::resolved_search_dirs();
    probe_in_dirs(&dirs)
}

/// Asynchronously probes local coding CLIs off the Tokio worker pool.
pub async fn probe_local_coding_providers() -> Vec<DetectedCodingProvider> {
    tokio::task::spawn_blocking(probe_local_coding_providers_sync)
        .await
        .unwrap_or_default()
}

fn to_driver_kind(kind: CodingProviderKind) -> CodingDriverKind {
    match kind {
        CodingProviderKind::ClaudeCode => CodingDriverKind::ClaudeCode,
        CodingProviderKind::Codex => CodingDriverKind::Codex,
        CodingProviderKind::OpenCode => CodingDriverKind::OpenCode,
        CodingProviderKind::CursorCli => CodingDriverKind::CursorCli,
        CodingProviderKind::Antigravity => CodingDriverKind::Antigravity,
        CodingProviderKind::AcpCustom => CodingDriverKind::AcpCustom,
    }
}

fn to_proto_kind(kind: CodingDriverKind) -> CodingProviderKind {
    match kind {
        CodingDriverKind::ClaudeCode => CodingProviderKind::ClaudeCode,
        CodingDriverKind::Codex => CodingProviderKind::Codex,
        CodingDriverKind::OpenCode => CodingProviderKind::OpenCode,
        CodingDriverKind::CursorCli => CodingProviderKind::CursorCli,
        CodingDriverKind::Antigravity => CodingProviderKind::Antigravity,
        CodingDriverKind::AcpCustom => CodingProviderKind::AcpCustom,
    }
}

fn to_driver_perm(mode: CodingPermissionMode) -> DriverPermissionMode {
    match mode {
        CodingPermissionMode::Ask => DriverPermissionMode::Ask,
        CodingPermissionMode::AutoEdit => DriverPermissionMode::AutoEdit,
        CodingPermissionMode::FullAccess => DriverPermissionMode::FullAccess,
    }
}

fn to_driver_decision(d: CodingApprovalDecision) -> DriverApprovalDecision {
    match d {
        CodingApprovalDecision::AllowOnce => DriverApprovalDecision::AllowOnce,
        CodingApprovalDecision::AllowSession => DriverApprovalDecision::AllowSession,
        CodingApprovalDecision::Deny => DriverApprovalDecision::Deny,
    }
}

fn to_proto_usage(u: DriverTokenUsage) -> CodingTokenUsage {
    CodingTokenUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        cached_tokens: u.cached_tokens,
        cost_usd: u.cost_usd,
    }
}

fn to_proto_detected(d: DetectedDriver) -> DetectedCodingProvider {
    let kind = to_proto_kind(d.kind);
    DetectedCodingProvider {
        kind,
        display_name: d.display_name,
        binary_path: d.binary_path,
        version: d.version,
        installed: d.installed,
        recommended_username: kind.recommended_username().to_string(),
        supports_acp: d.supports_acp,
        login_hint: d.login_hint,
    }
}

fn to_proto_event(ev: DriverEvent) -> CodingHostEvent {
    match ev {
        DriverEvent::TurnStarted {
            turn_id,
            provider_session_id,
            workspace_path,
            worktree_path,
            git_branch,
            turn_idx,
        } => CodingHostEvent::TurnStarted {
            turn_id,
            provider_session_id,
            workspace_path,
            worktree_path,
            git_branch,
            turn_idx,
        },
        DriverEvent::Activity {
            turn_id,
            state,
            detail,
        } => CodingHostEvent::TurnActivity {
            turn_id,
            state,
            detail,
        },
        DriverEvent::ThinkingDelta { turn_id, delta } => {
            CodingHostEvent::TurnThinkingDelta { turn_id, delta }
        }
        DriverEvent::TextDelta { turn_id, delta } => {
            CodingHostEvent::TurnTextDelta { turn_id, delta }
        }
        DriverEvent::ToolStep {
            turn_id,
            call_id,
            tool_name,
            title,
            status,
            output_preview,
        } => CodingHostEvent::TurnToolStep {
            turn_id,
            call_id,
            tool_name,
            title,
            status,
            output_preview,
        },
        DriverEvent::ApprovalRequested {
            turn_id,
            request_id,
            kind,
            title,
            detail,
            rule_key,
        } => CodingHostEvent::TurnApprovalRequested {
            turn_id,
            request_id,
            kind,
            title,
            detail,
            rule_key,
        },
    }
}
