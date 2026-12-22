//! Unified server-side Fabushi Harness Operations (`FabushiServerOps`).
//!
//! Replaces the parallel `OrcaBotsFacade` + `OrcaIdeFacade` + 9 separate SQLite DBs with ONE
//! cohesive facade backed strictly by [`crate::storage::FabushiStateDb`],
//! [`crate::memory::FabushiMemoryService`], [`crate::workspace::WorkspaceManager`], and
//! [`crate::mcp::FabushiToolRelay`].

pub mod bots;
mod bots_ext;
pub mod types;
pub mod workspace_ops;

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::{Value, json};

use crate::browser_service::{
    BrowserRpcContext, FabushiBrowserRpcHandler, LiveBrowserRpcConfig, LiveBrowserRpcService,
    is_browser_rpc_method,
};
use crate::computer_use::FabushiLiteModeService;
use crate::engine::FabushiTaskOrchestrator;
use crate::federation::FabushiFederationService;
use crate::gateway::InputGuardrailPreflight;
use crate::memory::FabushiMemoryService;
use crate::storage::FabushiStateDb;

pub use bots::FabushiBotsOps;
pub use types::{
    ArtifactRecord, AutomationWatchRecord, BotGroupRecord, BotItemRecord, BotRecord,
    CreateBotInput, DiffAnnotationRecord, ExecutionHostRecord, JournalEntryRecord,
    LOCAL_EXECUTION_HOST_ID, OrchestrationGateRecord, OrchestrationMessageRecord,
    OrchestrationRunRecord, OrchestrationTaskRecord, PatchBotInput, ServerOpsError,
    ServerOpsSummary, UpNextEntry, VaultIndexDoc, WebhookCallRecord, WebhookRecord, WorktreeEntry,
};
pub use workspace_ops::FabushiWorkspaceOps;

/// Single unified server-side operations handle mounted per user inside `FabushiHarnessService`.
pub struct FabushiServerOps {
    state_db: Arc<FabushiStateDb>,
    bots: Arc<FabushiBotsOps>,
    federation: Arc<FabushiFederationService>,
    tasks: Arc<FabushiTaskOrchestrator>,
    lite_mode: Arc<FabushiLiteModeService>,
    input_guardrails: Arc<InputGuardrailPreflight>,
    workspace: Arc<FabushiWorkspaceOps>,
    browser_rpc: Arc<RwLock<Arc<dyn FabushiBrowserRpcHandler>>>,
    browser_rpc_custom: Arc<std::sync::atomic::AtomicBool>,
}

impl FabushiServerOps {
    pub fn new(
        state_db: Arc<FabushiStateDb>,
        memory: Arc<FabushiMemoryService>,
        worktrees_root: PathBuf,
    ) -> Self {
        let browser_dir = worktrees_root.join("browser_service");
        let bots = Arc::new(FabushiBotsOps::new(Arc::clone(&state_db), memory));
        let federation = Arc::new(FabushiFederationService::new(
            Arc::clone(&state_db),
            Some(Arc::clone(&bots)),
        ));
        let tasks = Arc::new(FabushiTaskOrchestrator::new(Arc::clone(&state_db)));
        let lite_mode = Arc::new(FabushiLiteModeService::new(Arc::clone(&state_db)));
        let input_guardrails = Arc::new(InputGuardrailPreflight::default());
        let workspace = Arc::new(FabushiWorkspaceOps::new(
            Arc::clone(&state_db),
            worktrees_root,
        ));
        let default_browser_rpc: Arc<dyn FabushiBrowserRpcHandler> =
            Arc::new(LiveBrowserRpcService::new(LiveBrowserRpcConfig::new(browser_dir)));
        Self {
            state_db,
            bots,
            federation,
            tasks,
            lite_mode,
            input_guardrails,
            workspace,
            browser_rpc: Arc::new(RwLock::new(default_browser_rpc)),
            browser_rpc_custom: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Builder hook attaching a live [`FabushiBrowserRpcHandler`] (e.g. wired with
    /// `ExtensionHub` and/or `BotBrowserOrchestrator`).
    pub fn with_browser_rpc(self, handler: Arc<dyn FabushiBrowserRpcHandler>) -> Self {
        self.set_browser_rpc(handler);
        self
    }

    /// Replaces the active [`FabushiBrowserRpcHandler`] atomically at runtime.
    pub fn set_browser_rpc(&self, handler: Arc<dyn FabushiBrowserRpcHandler>) {
        *self.browser_rpc.write() = handler;
        self.browser_rpc_custom
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Lazily installs a custom [`FabushiBrowserRpcHandler`] once if only the default
    /// standalone handler is currently mounted.
    pub fn ensure_browser_rpc_with<F>(&self, build: F) -> Arc<dyn FabushiBrowserRpcHandler>
    where
        F: FnOnce() -> Arc<dyn FabushiBrowserRpcHandler>,
    {
        if self
            .browser_rpc_custom
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Arc::clone(&self.browser_rpc.read());
        }
        let mut guard = self.browser_rpc.write();
        if !self
            .browser_rpc_custom
            .load(std::sync::atomic::Ordering::Acquire)
        {
            *guard = build();
            self.browser_rpc_custom
                .store(true, std::sync::atomic::Ordering::Release);
        }
        Arc::clone(&guard)
    }

    pub fn browser_rpc(&self) -> Arc<dyn FabushiBrowserRpcHandler> {
        Arc::clone(&self.browser_rpc.read())
    }

    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    pub fn bots(&self) -> &Arc<FabushiBotsOps> {
        &self.bots
    }

    pub fn federation(&self) -> &Arc<FabushiFederationService> {
        &self.federation
    }

    pub fn tasks(&self) -> &Arc<FabushiTaskOrchestrator> {
        &self.tasks
    }

    pub fn lite_mode(&self) -> &Arc<FabushiLiteModeService> {
        &self.lite_mode
    }

    pub fn input_guardrails(&self) -> &Arc<InputGuardrailPreflight> {
        &self.input_guardrails
    }

    pub fn workspace(&self) -> &Arc<FabushiWorkspaceOps> {
        &self.workspace
    }

    pub fn summary(&self) -> Result<ServerOpsSummary, ServerOpsError> {
        Ok(ServerOpsSummary {
            bots_count: self.bots.list_bots()?.len(),
            groups_count: self.bots.list_groups()?.len(),
            webhooks_count: self.bots.list_webhooks()?.len(),
            automations_count: self.bots.list_automations()?.len(),
            worktrees_count: self.workspace.list_worktrees()?.len(),
            orchestration_runs_count: self.workspace.list_runs()?.len(),
            artifacts_count: self.workspace.list_artifacts()?.len(),
        })
    }

    /// Unified JSON-RPC dispatcher backing `POST /api/v1/fabushi/rpc` (and legacy `/api/v1/orca/rpc`).
    pub async fn dispatch_rpc(&self, method: &str, params: Value) -> Result<Value, ServerOpsError> {
        self.dispatch_rpc_with_context(method, params, None).await
    }

    /// Unified JSON-RPC dispatcher accepting an authoritative [`BrowserRpcContext`] (member ID & caller scope).
    pub async fn dispatch_rpc_with_context(
        &self,
        method: &str,
        params: Value,
        browser_ctx: Option<&BrowserRpcContext>,
    ) -> Result<Value, ServerOpsError> {
        const SUPPORTED_METHODS: &str = "harness.summary, status.get, bots.list, bots.create, bots.delete, groups.list, worktrees.list, artifacts.list, orchestration.runs.list, hosts.list, profile.get, profile.set, browser.status, browser.spaces, browser.tabs, browser.snapshot, browser.run, browser.js, browser.code, browser.profiles, browser.emergency_stop";
        let started = std::time::Instant::now();
        let method_clean = method.trim();
        if method_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(format!(
                "RPC `method` cannot be empty. Fix: pass one of [{SUPPORTED_METHODS}]"
            )));
        }
        let res = if is_browser_rpc_method(method_clean) {
            let handler = self.browser_rpc();
            let default_ctx = BrowserRpcContext::default();
            let ctx = browser_ctx.unwrap_or(&default_ctx);
            handler
                .handle_browser_rpc(ctx, method_clean, params)
                .await
                .map_err(ServerOpsError::from)
        } else {
            match method_clean {
                "harness.summary" | "status.get" => Ok(serde_json::to_value(self.summary()?)?),
                "bots.list" => Ok(serde_json::to_value(self.bots.list_bots()?)?),
                "bots.create" => {
                    let input: CreateBotInput = serde_json::from_value(params).map_err(|e| {
                        ServerOpsError::InvalidArgument(format!(
                            "invalid `bots.create` params: {e}. Fix: pass {{\"name\": \"My Bot\", \"agent\": \"fabushi\"}}"
                        ))
                    })?;
                    Ok(serde_json::to_value(self.bots.create_bot(input)?)?)
                }
                "bots.delete" => {
                    let id = params
                        .get("bot_id")
                        .or_else(|| params.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ServerOpsError::InvalidArgument(
                                "missing non-empty `bot_id` in `bots.delete` params. Fix: pass {\"bot_id\": \"bot_<id>\"}"
                                    .into(),
                            )
                        })?;
                    Ok(json!({ "deleted": self.bots.delete_bot(id)? }))
                }
                "groups.list" => Ok(serde_json::to_value(self.bots.list_groups()?)?),
                "worktrees.list" => Ok(serde_json::to_value(self.workspace.list_worktrees()?)?),
                "artifacts.list" => Ok(serde_json::to_value(self.workspace.list_artifacts()?)?),
                "orchestration.runs.list" => Ok(serde_json::to_value(self.workspace.list_runs()?)?),
                "hosts.list" => Ok(serde_json::to_value(self.workspace.list_hosts()?)?),
                "profile.get" => self.workspace.get_profile_state(),
                "profile.set" => self.workspace.set_profile_state(params),
                "plugins.invokeAction" => Err(ServerOpsError::Unavailable(
                    "external plugin execution is disabled in Fabushi unified harness. Fix: use native Fabushi MCP tools or /api/v1/fabushi/relay/*".into(),
                )),
                other => Err(ServerOpsError::NotFound(format!(
                    "unknown RPC method `{other}`. Fix: use one of [{SUPPORTED_METHODS}]"
                ))),
            }
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match &res {
            Ok(_) => tracing::debug!(
                method = %method_clean,
                phase = "server_ops_rpc",
                elapsed_ms,
                "Dispatched Fabushi RPC method"
            ),
            Err(err) => tracing::warn!(
                method = %method_clean,
                phase = "server_ops_rpc",
                elapsed_ms,
                error_code = err.code(),
                error = %crate::engine::p0::bounded_diag_snippet(&err.to_string(), 240),
                "Fabushi RPC method failed"
            ),
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::L1MemoryLimits;

    #[tokio::test]
    async fn server_ops_crud_and_rpc_work_on_single_state_db() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
        let mem = Arc::new(
            FabushiMemoryService::open(
                dir.path().join("l1"),
                Arc::clone(&db),
                dir.path().join("search.db"),
                L1MemoryLimits::default(),
            )
            .expect("mem"),
        );
        let ops = FabushiServerOps::new(db, mem, dir.path().join("wt"));

        let bot = ops
            .bots()
            .create_bot(CreateBotInput {
                name: "Fabushi Helper".into(),
                ..Default::default()
            })
            .expect("create bot");
        assert_eq!(ops.bots().list_bots().expect("list").len(), 1);
        let run = ops
            .workspace()
            .create_run("Demo Run".into(), None, json!({}))
            .expect("run");
        assert_eq!(run.host_id, LOCAL_EXECUTION_HOST_ID);
        let rpc_res = ops
            .dispatch_rpc("harness.summary", json!({}))
            .await
            .expect("rpc");
        assert_eq!(rpc_res["bots_count"], 1);
        assert_eq!(rpc_res["orchestration_runs_count"], 1);
        assert!(ops.bots().delete_bot(&bot.id).expect("del"));
    }

    #[tokio::test]
    async fn server_ops_fails_fast_on_kv_injection_blank_fields_and_unknown_rpc() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
        let mem = Arc::new(
            FabushiMemoryService::open(
                dir.path().join("l1"),
                Arc::clone(&db),
                dir.path().join("search.db"),
                L1MemoryLimits::default(),
            )
            .expect("mem"),
        );
        let ops = FabushiServerOps::new(db, mem, dir.path().join("wt"));

        // KV prefix injection in custom bot_id fails fast.
        let inject_err = ops
            .bots()
            .create_bot(CreateBotInput {
                id: Some("bad:injected".into()),
                name: "Bot".into(),
                ..Default::default()
            })
            .expect_err("colon in bot_id must fail");
        assert_eq!(inject_err.code(), "invalid_argument");
        assert!(inject_err.to_string().contains("Fix:"));

        // Empty webhook secret fails fast (never hashes empty string).
        let wh_err = ops
            .bots()
            .create_webhook("bot_1".into(), "Hook".into(), "   ")
            .expect_err("blank webhook secret must fail");
        assert_eq!(wh_err.code(), "invalid_argument");

        // Unknown RPC lists supported methods.
        let rpc_err = ops
            .dispatch_rpc("bots.nonexistent", json!({}))
            .await
            .expect_err("unknown rpc must fail");
        assert_eq!(rpc_err.code(), "not_found");
        assert!(rpc_err.to_string().contains("harness.summary"));

        // Invalid diff annotation line=0 fails fast.
        let ann_err = ops
            .workspace()
            .create_diff_annotation(None, "src/lib.rs".into(), 0, "note".into(), "alice".into())
            .expect_err("line=0 must fail");
        assert_eq!(ann_err.code(), "invalid_argument");
    }

    #[tokio::test]
    async fn webhook_ingest_enforces_constant_time_secret_and_fails_closed_on_missing_or_corrupt_hash()
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
        let mem = Arc::new(
            FabushiMemoryService::open(
                dir.path().join("l1"),
                Arc::clone(&db),
                dir.path().join("search.db"),
                L1MemoryLimits::default(),
            )
            .expect("mem"),
        );
        let ops = FabushiServerOps::new(Arc::clone(&db), mem, dir.path().join("wt"));

        let hook = ops
            .bots()
            .create_webhook("bot_1".into(), "Signed Hook".into(), "top-secret-key-42")
            .expect("create webhook");

        // 1. Missing secret -> 401 Unauthorized.
        let err_missing = ops
            .bots()
            .ingest_webhook(&hook.id, None, "push".into(), json!({}))
            .expect_err("missing secret must fail");
        assert_eq!(err_missing.http_status_code(), 401);
        assert_eq!(err_missing.code(), "unauthorized");

        // 2. Wrong secret -> 401 Unauthorized.
        let err_wrong = ops
            .bots()
            .ingest_webhook(&hook.id, Some("wrong-key"), "push".into(), json!({}))
            .expect_err("wrong secret must fail");
        assert_eq!(err_wrong.http_status_code(), 401);
        assert_eq!(err_wrong.code(), "unauthorized");

        // 3. Valid secret -> succeeds and persists call record.
        let call = ops
            .bots()
            .ingest_webhook(
                &hook.id,
                Some("top-secret-key-42"),
                "push".into(),
                json!({ "ok": true }),
            )
            .expect("valid secret must succeed");
        assert_eq!(call.status, "accepted");
        assert_eq!(ops.bots().list_webhook_calls(&hook.id).expect("calls").len(), 1);

        // 4. Corrupt / empty stored secret_sha256 -> fails closed with 401 Unauthorized.
        for bad_hash in ["", "not-hex!!!", "deadbeef"] {
            let mut corrupt = hook.clone();
            corrupt.secret_sha256 = bad_hash.to_string();
            let raw = serde_json::to_string(&corrupt).expect("serialize");
            db.kv_set(&format!("ops:webhook:{}", hook.id), &raw)
                .expect("write corrupt webhook");
            let err_corrupt = ops
                .bots()
                .ingest_webhook(
                    &hook.id,
                    Some("top-secret-key-42"),
                    "push".into(),
                    json!({}),
                )
                .expect_err("corrupt secret_sha256 must fail closed");
            assert_eq!(err_corrupt.http_status_code(), 401);
            assert_eq!(err_corrupt.code(), "unauthorized");
        }
    }

    #[tokio::test]
    async fn browser_rpc_methods_dispatch_through_server_ops_and_never_404() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
        let mem = Arc::new(
            FabushiMemoryService::open(
                dir.path().join("l1"),
                Arc::clone(&db),
                dir.path().join("search.db"),
                L1MemoryLimits::default(),
            )
            .expect("mem"),
        );
        let ops = FabushiServerOps::new(db, mem, dir.path().join("wt"));

        let status = ops
            .dispatch_rpc("browser.status", json!({}))
            .await
            .expect("browser.status");
        assert_eq!(status["ok"], true);
        assert_eq!(status["cef_available"], false);

        let created = ops
            .dispatch_rpc(
                "browser.spaces",
                json!({ "action": "create", "name": "Ops Space" }),
            )
            .await
            .expect("browser.spaces create");
        assert_eq!(created["space"]["space_id"], "sp_1");

        let tabs = ops
            .dispatch_rpc("browser.tabs", json!({ "action": "list", "space_id": "sp_1" }))
            .await
            .expect("browser.tabs list");
        assert_eq!(tabs["ok"], true);

        for (method, params) in [
            ("browser.snapshot", json!({ "scope": "viewport" })),
            (
                "browser.run",
                json!({ "steps": [{ "action": "snapshot" }] }),
            ),
            ("browser.js", json!({ "code": "console.log('ok')" })),
            ("browser.code", json!({ "script": "console.log('ok')" })),
        ] {
            let err = ops
                .dispatch_rpc(method, params)
                .await
                .expect_err("without CEF/ext must return unavailable, not 404");
            assert_eq!(err.http_status_code(), 503, "method={method}");
            assert_ne!(err.code(), "not_found", "method={method}");
        }

        let stop = ops
            .dispatch_rpc("browser.emergency_stop", json!({ "reason": "test halt" }))
            .await
            .expect("browser.emergency_stop");
        assert_eq!(stop["ok"], true);
        assert_eq!(stop["reason"], "test halt");
    }
}


