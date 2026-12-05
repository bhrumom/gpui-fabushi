//! Unified server-side Fabushi Harness Operations (`FabushiServerOps`).
//!
//! Replaces the parallel `OrcaBotsFacade` + `OrcaIdeFacade` + 9 separate SQLite DBs with ONE
//! cohesive facade backed strictly by [`crate::storage::FabushiStateDb`],
//! [`crate::memory::FabushiMemoryService`], [`crate::workspace::WorkspaceManager`], and
//! [`crate::mcp::FabushiToolRelay`].

pub mod bots;
pub mod types;
pub mod workspace_ops;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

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
    workspace: Arc<FabushiWorkspaceOps>,
}

impl FabushiServerOps {
    pub fn new(
        state_db: Arc<FabushiStateDb>,
        memory: Arc<FabushiMemoryService>,
        worktrees_root: PathBuf,
    ) -> Self {
        let bots = Arc::new(FabushiBotsOps::new(Arc::clone(&state_db), memory));
        let workspace = Arc::new(FabushiWorkspaceOps::new(
            Arc::clone(&state_db),
            worktrees_root,
        ));
        Self {
            state_db,
            bots,
            workspace,
        }
    }

    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    pub fn bots(&self) -> &Arc<FabushiBotsOps> {
        &self.bots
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
        match method.trim() {
            "harness.summary" | "status.get" => Ok(serde_json::to_value(self.summary()?)?),
            "bots.list" => Ok(serde_json::to_value(self.bots.list_bots()?)?),
            "bots.create" => {
                let input: CreateBotInput = serde_json::from_value(params)?;
                Ok(serde_json::to_value(self.bots.create_bot(input)?)?)
            }
            "bots.delete" => {
                let id = params
                    .get("bot_id")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ServerOpsError::InvalidArgument("missing `bot_id`".into()))?;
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
                "external plugin execution is disabled in Fabushi unified harness".into(),
            )),
            other => Err(ServerOpsError::NotFound(format!(
                "unknown RPC method `{other}`"
            ))),
        }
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
}
