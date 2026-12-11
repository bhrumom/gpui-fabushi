//! Self-contained per-account local Fabushi Bot Fusion runtime backed by atomic JSON persistence.
//!
//! Replaces the legacy `openbot_runtime::OpenBotHostRuntime` + `openbot_storage::AgentMemoryStore`
//! coupling inside `gpui_telegram_desktop` while preserving real per-account disk isolation for
//! agents, skills, memories, routines, workflows, and message queues.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::marketplace::McpServerConfig;
use fabushi_ui_specs::contracts::avatar::AvatarHue;
use fabushi_ui_specs::contracts::queue::{QueueDeliveryStatus, QueueSender};
use fabushi_ui_specs::contracts::routines::{
    RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace, RoutineSchedule,
};
use fabushi_ui_specs::contracts::workflows::{
    WORKFLOW_MAX_VERSIONS, WorkflowBranch, WorkflowDetail, WorkflowEdge, WorkflowFieldValue,
    WorkflowGraph, WorkflowLastRunSummary, WorkflowNode, WorkflowNodeKind, WorkflowRunStatus,
    WorkflowSummary, WorkflowVersionKind,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateAgentRequest {
    pub name: String,
    pub title: String,
    pub description: String,
    pub allow_automation: Option<bool>,
    pub computer_use: Option<bool>,
    pub avatar_seed: Option<String>,
    pub avatar_hue: Option<AvatarHue>,
    pub avatar_color: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionAgentRecord {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionMemoryInner {
    pub id: String,
    pub text: String,
    pub origin: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionMemoryRecord {
    pub entry: FusionMemoryInner,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveSkillInput {
    pub agent_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub triggers: Vec<String>,
    pub tools: Vec<String>,
    pub origin: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionSkillRecord {
    pub skill_id: String,
    pub agent_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutineSaveRequest {
    pub owner_id: String,
    pub routine_id: Option<String>,
    pub is_channel: bool,
    pub name: String,
    pub instruction: String,
    pub timezone: String,
    pub active: bool,
    pub schedule: Option<RoutineSchedule>,
    pub webhook_event_type: Option<String>,
    pub webhook_filters: Vec<String>,
    pub webhook_secret: Option<String>,
    pub limit_policy: RoutineLimitPolicy,
    pub missed_policy: RoutineMissedPolicy,
    pub run_in: RoutineRunPlace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionRoutineTrigger {
    pub schedule: RoutineSchedule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionRoutineRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub instruction: String,
    pub timezone: String,
    pub active: bool,
    pub trigger: FusionRoutineTrigger,
    #[serde(default)]
    pub limit_policy: Option<RoutineLimitPolicy>,
    #[serde(default)]
    pub missed_policy: Option<RoutineMissedPolicy>,
    #[serde(default)]
    pub run_in: Option<RoutineRunPlace>,
}

#[derive(Debug, Clone)]
pub struct RoutineRunRequest {
    pub owner_id: String,
    pub routine_id: String,
    pub is_channel: bool,
    pub kind: RoutineRunKind,
    pub source: Option<String>,
    pub payload: Option<String>,
    pub wait_id: Option<String>,
    pub quiet_no_update: bool,
    pub report_text: Option<String>,
    pub await_events: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RoutineRunOutcome {
    pub run_id: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct WorkflowSaveRequest {
    pub workflow_id: Option<String>,
    pub title: String,
    pub graph: WorkflowGraph,
    pub raw_json_bytes: Option<Vec<u8>>,
    pub allow_loops: bool,
    pub base_revision: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WorkflowSaveResult {
    pub workflow_id: String,
    pub node_count: usize,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowLastRun {
    pub status: String,
    #[serde(default)]
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSummaryRecord {
    pub id: String,
    pub title: String,
    pub steps: u32,
    #[serde(default)]
    pub updated_at: String,
    pub last_run: Option<WorkflowLastRun>,
    #[serde(default)]
    pub paused: Option<bool>,
}

impl WorkflowSummaryRecord {
    pub fn to_contract_summary(&self) -> WorkflowSummary {
        WorkflowSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            steps: self.steps,
            updated_at: self.updated_at.clone(),
            last_run: self.last_run.as_ref().map(|lr| WorkflowLastRunSummary {
                status: parse_fusion_run_status(&lr.status),
                at: lr.at.clone(),
            }),
            paused: self.paused.filter(|p| *p),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDetailRecord {
    pub summary: WorkflowSummaryRecord,
    pub graph: WorkflowGraph,
    #[serde(default)]
    pub revision: u64,
}

impl WorkflowDetailRecord {
    pub fn to_contract_detail(&self) -> WorkflowDetail {
        WorkflowDetail {
            summary: self.summary.to_contract_summary(),
            graph: self.graph.clone(),
            revision: self.revision,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredWorkflowVersion {
    pub id: String,
    pub revision: u64,
    pub kind: WorkflowVersionKind,
    pub at: String,
    pub graph: WorkflowGraph,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunRequest {
    pub workflow_id: String,
    pub run_id: Option<String>,
    pub payload: Option<String>,
    pub approve_node: Option<String>,
    pub reject_node: Option<String>,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunStepOutcome {
    pub node_id: String,
    pub kind: String,
    pub status: String,
    pub output: Option<String>,
    #[serde(default)]
    pub branch: Option<WorkflowBranch>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunOutcome {
    pub run_id: String,
    pub status: String,
    pub steps: Vec<WorkflowRunStepOutcome>,
    pub pending_approval_node: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunHistoryRecord {
    pub run_id: String,
    pub workflow_id: String,
    pub number: u32,
    pub status: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub steps: Vec<WorkflowRunStepOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFusionWorkflowRun {
    run_id: String,
    workflow_id: String,
    #[serde(default)]
    number: u32,
    graph: WorkflowGraph,
    payload: Option<String>,
    status: String,
    #[serde(default)]
    started_at: String,
    #[serde(default)]
    ended_at: Option<String>,
    steps: Vec<WorkflowRunStepOutcome>,
    pending_approval_node: Option<String>,
    #[serde(default)]
    condition_results: BTreeMap<String, bool>,
}

fn parse_fusion_run_status(raw: &str) -> WorkflowRunStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "running" | "queued" => WorkflowRunStatus::Running,
        "approval" | "awaiting_approval" => WorkflowRunStatus::Approval,
        "stopping" => WorkflowRunStatus::Stopping,
        "done" | "completed" => WorkflowRunStatus::Done,
        "stopped" | "cancelled" | "canceled" => WorkflowRunStatus::Stopped,
        "failed" | "rejected" | "error" => WorkflowRunStatus::Failed,
        _ => WorkflowRunStatus::Done,
    }
}

#[derive(Debug, Clone)]
pub struct QueueAddInput {
    pub agent_id: String,
    pub text: String,
    pub task_id: Option<String>,
    pub attachments: Vec<String>,
    pub welcome: bool,
    pub sender: Option<QueueSender>,
    pub sender_member: Option<String>,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionQueueItem {
    pub delivery_id: String,
    pub text: String,
    pub status: QueueDeliveryStatus,
    pub sender: QueueSender,
    pub position: Option<u32>,
    pub steered: bool,
    pub created_at: String,
    #[serde(default)]
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FusionQueueList {
    pub paused: bool,
    pub active_turn_id: Option<String>,
    pub items: Vec<FusionQueueItem>,
}

#[derive(Debug, Clone)]
pub struct QueueSteerInput {
    pub agent_id: String,
    pub delivery_id: String,
    pub expected_turn_id: String,
    pub routine_turn: bool,
}

#[derive(Debug, Clone)]
pub struct QueueSteerOutcome {
    pub steered: bool,
    pub steer_refused: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SideQuestionInput {
    pub agent_id: String,
    pub question: String,
    pub task_id: Option<String>,
    pub earlier: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SideQuestionOutcome {
    pub answer: String,
}

#[derive(Debug, Clone)]
pub struct BranchThreadInput {
    pub agent_id: String,
    pub message_id: String,
    pub request_id: String,
    pub source_task_id: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BranchThreadOutcome {
    pub thread_id: String,
    pub cloned_messages: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFusionThreadBranch {
    thread_id: String,
    agent_id: String,
    source_message_id: String,
    request_id: String,
    source_task_id: Option<String>,
    title: Option<String>,
    created_at: String,
}

/// Prefix returned in `Ok(...)` by [`WorkflowStepExecutor`] when a step exits with standard
/// exit code `10` (`NO_OP` / clean skip) so downstream `Output` nodes skip cleanly without
/// error or notification spam.
pub const STEP_SKIPPED_MARKER_PREFIX: &str = "step_skipped:";

/// Pluggable execution backend for non-deterministic workflow nodes (`Agent`, `Llm`, `Image`,
/// `Run`, `Asset`, `Output` delivery, or custom `Condition` evaluation).
///
/// When absent, [`FabushiBotFusionRuntime`] MUST fail honestly with `"unavailable"` rather than
/// echoing prompt text as `"done"`.
pub trait WorkflowStepExecutor: Send + Sync {
    fn execute_node(
        &self,
        node: &WorkflowNode,
        upstream_output: Option<&str>,
        payload: Option<&str>,
    ) -> Result<String, String>;

    /// Optional real delivery hook for [`WorkflowNodeKind::Output`] nodes (e.g. desktop
    /// notification or chat message delivery). Returns `None` to fall back to pass-through
    /// output formatting when not implemented by a test stub.
    fn deliver_output(
        &self,
        _node: &WorkflowNode,
        _upstream_output: Option<&str>,
        _payload: Option<&str>,
    ) -> Option<Result<String, String>> {
        None
    }
}

/// Pluggable execution backend for manual/scheduled routine runs.
pub trait RoutineStepExecutor: Send + Sync {
    fn run_routine(
        &self,
        routine: &FusionRoutineRecord,
        req: &RoutineRunRequest,
    ) -> Result<RoutineRunOutcome, String>;
}

/// Pluggable execution backend for ephemeral side-questions (`$side`).
pub trait SideQuestionExecutor: Send + Sync {
    fn answer_side_question(&self, input: &SideQuestionInput) -> Result<SideQuestionOutcome, String>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedFusionState {
    agents: Vec<FusionAgentRecord>,
    memories: BTreeMap<String, Vec<FusionMemoryRecord>>,
    skills: Vec<FusionSkillRecord>,
    mcp_servers: Vec<McpServerConfig>,
    routines: Vec<FusionRoutineRecord>,
    workflows: Vec<WorkflowDetailRecord>,
    #[serde(default)]
    workflow_versions: BTreeMap<String, Vec<StoredWorkflowVersion>>,
    #[serde(default)]
    workflow_run_counters: BTreeMap<String, u32>,
    #[serde(default)]
    workflow_runs: BTreeMap<String, StoredFusionWorkflowRun>,
    queues: BTreeMap<String, FusionQueueList>,
    #[serde(default)]
    branches: Vec<StoredFusionThreadBranch>,
    #[serde(default)]
    mcp_server_access: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    local_marketplace_connections: Vec<gpui_telegram_proto::marketplace::MarketplaceConnectionDto>,
    #[serde(default)]
    local_connector_secrets: BTreeMap<String, String>,
}

static FUSION_ATOMIC_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone)]
pub struct FabushiBotFusionRuntime {
    state_path: PathBuf,
    state: Arc<RwLock<PersistedFusionState>>,
    workflow_service: Option<Arc<fabushi_harness::FabushiWorkflowService>>,
    workflow_executor: Option<Arc<dyn WorkflowStepExecutor>>,
    routine_executor: Option<Arc<dyn RoutineStepExecutor>>,
    side_question_executor: Option<Arc<dyn SideQuestionExecutor>>,
}

impl FabushiBotFusionRuntime {
    pub fn open(data_dir: &Path) -> Result<Arc<Self>, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(data_dir)
                .map_err(|e| {
                    eprintln!(
                        "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: failed to create data directory dir={} error={e}",
                        data_dir.display()
                    );
                    format!("failed to create Fabushi Bot Fusion directory '{}': {e}", data_dir.display())
                })?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(data_dir).map_err(|e| {
                eprintln!(
                    "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: failed to create data directory dir={} error={e}",
                    data_dir.display()
                );
                format!("failed to create Fabushi Bot Fusion directory '{}': {e}", data_dir.display())
            })?;
        }

        let state_path = data_dir.join("fabushi-fusion-state.json");
        let loaded = match std::fs::read(&state_path) {
            Ok(bytes) => match serde_json::from_slice::<PersistedFusionState>(&bytes) {
                Ok(parsed) => parsed,
                Err(parse_err) => {
                    let backup_path = quarantine_corrupt_state_file(&state_path)?;
                    eprintln!(
                        "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: corrupt Fabushi Bot Fusion state JSON quarantined (refusing silent reset) path={} backup_path={} corrupt_bytes={} error={parse_err}",
                        state_path.display(),
                        backup_path.display(),
                        bytes.len()
                    );
                    return Err(format!(
                        "corrupt Fabushi Bot Fusion state at '{}': {parse_err}; preserved corrupt file at '{}' instead of resetting user data",
                        state_path.display(),
                        backup_path.display()
                    ));
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                PersistedFusionState::default()
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: failed to read state file path={} error={err}",
                    state_path.display()
                );
                return Err(format!(
                    "failed to read Fabushi Bot Fusion state '{}': {err}",
                    state_path.display()
                ));
            }
        };

        Ok(Arc::new(Self {
            state_path,
            state: Arc::new(RwLock::new(loaded)),
            workflow_service: None,
            workflow_executor: None,
            routine_executor: None,
            side_question_executor: None,
        }))
    }

    pub fn with_workflow_service(
        &self,
        service: Arc<fabushi_harness::FabushiWorkflowService>,
    ) -> Arc<Self> {
        let mut cloned = self.clone();
        cloned.workflow_service = Some(service);
        Arc::new(cloned)
    }

    pub fn workflow_service(&self) -> Option<&Arc<fabushi_harness::FabushiWorkflowService>> {
        self.workflow_service.as_ref()
    }

    pub fn with_workflow_executor(
        &self,
        executor: Arc<dyn WorkflowStepExecutor>,
    ) -> Arc<Self> {
        let mut cloned = self.clone();
        cloned.workflow_executor = Some(executor);
        Arc::new(cloned)
    }

    pub fn with_routine_executor(
        &self,
        executor: Arc<dyn RoutineStepExecutor>,
    ) -> Arc<Self> {
        let mut cloned = self.clone();
        cloned.routine_executor = Some(executor);
        Arc::new(cloned)
    }

    pub fn with_side_question_executor(
        &self,
        executor: Arc<dyn SideQuestionExecutor>,
    ) -> Arc<Self> {
        let mut cloned = self.clone();
        cloned.side_question_executor = Some(executor);
        Arc::new(cloned)
    }

    fn persist(&self) -> Result<(), String> {
        use std::io::Write as _;

        let snap = self.state.read().clone();
        let bytes = serde_json::to_vec(&snap).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: failed to serialize state path={} error={e}",
                self.state_path.display()
            );
            format!("failed to serialize Fabushi Bot Fusion state: {e}")
        })?;

        let parent = self
            .state_path
            .parent()
            .ok_or_else(|| format!("state path '{}' has no parent directory", self.state_path.display()))?;
        let seq = FUSION_ATOMIC_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".fabushi-fusion-state.{}.{}.tmp",
            std::process::id(),
            seq
        ));

        let write_res = (|| -> Result<(), String> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp).map_err(|e| {
                format!("failed to create temp state file '{}': {e}", tmp.display())
            })?;
            file.write_all(&bytes).map_err(|e| {
                format!("failed to write temp state file '{}': {e}", tmp.display())
            })?;
            file.sync_all().map_err(|e| {
                format!("failed to fsync temp state file '{}': {e}", tmp.display())
            })?;
            drop(file);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(
                    |e| {
                        format!(
                            "failed to enforce 0600 permissions on temp state file '{}': {e}",
                            tmp.display()
                        )
                    },
                )?;
            }
            std::fs::rename(&tmp, &self.state_path).map_err(|e| {
                format!(
                    "failed to atomically replace '{}' with '{}': {e}",
                    self.state_path.display(),
                    tmp.display()
                )
            })?;
            #[cfg(unix)]
            if let Ok(dir_file) = std::fs::File::open(parent) {
                if let Err(err) = dir_file.sync_all() {
                    eprintln!(
                        "[FabushiDesktop][WARN][bot_fusion_runtime] parent directory fsync failed dir={} error={err}",
                        parent.display()
                    );
                }
            }
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp);
            eprintln!(
                "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: atomic persistence failed path={} error={err}",
                self.state_path.display()
            );
            return Err(err);
        }
        Ok(())
    }

    pub fn database(&self) -> Self {
        self.clone()
    }

    pub fn agents(&self) -> Self {
        self.clone()
    }

    pub fn skills(&self) -> Self {
        self.clone()
    }

    pub fn mcp(&self) -> Self {
        self.clone()
    }

    pub fn routines(&self) -> Self {
        self.clone()
    }

    pub fn workflows(&self) -> Self {
        self.clone()
    }

    pub fn scheduler(&self) -> Self {
        self.clone()
    }

    // --- Agents ---
    pub fn list_agents(&self) -> Vec<FusionAgentRecord> {
        self.state.read().agents.clone()
    }

    pub fn get_agent(&self, id: &str) -> Option<FusionAgentRecord> {
        self.state
            .read()
            .agents
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    pub fn create_agent_full(&self, req: CreateAgentRequest) -> Result<FusionAgentRecord, String> {
        let rec = FusionAgentRecord {
            id: format!("agent-{}", uuid::Uuid::new_v4().simple()),
            name: req.name,
            title: req.title,
            description: req.description,
        };
        self.state.write().agents.push(rec.clone());
        self.persist()?;
        Ok(rec)
    }

    pub fn update_agent_identity(
        &self,
        id: &str,
        name: &str,
        description: &str,
    ) -> Result<bool, String> {
        let next_name = name.trim();
        let next_desc = description.trim();
        let mut changed = false;
        {
            let mut st = self.state.write();
            if let Some(agent) = st.agents.iter_mut().find(|a| a.id == id) {
                if !next_name.is_empty() && agent.name != next_name {
                    agent.name = next_name.to_string();
                    changed = true;
                }
                if agent.description != next_desc {
                    agent.description = next_desc.to_string();
                    changed = true;
                }
            }
        }
        if changed {
            self.persist()?;
        }
        Ok(changed)
    }

    // --- Memories ---
    pub fn list(&self, agent_id: &str) -> Result<Vec<FusionMemoryRecord>, String> {
        Ok(self
            .state
            .read()
            .memories
            .get(agent_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn create_manual(&self, agent_id: &str, text: &str) -> Result<FusionMemoryRecord, String> {
        let rec = FusionMemoryRecord {
            entry: FusionMemoryInner {
                id: format!("mem-{}", uuid::Uuid::new_v4().simple()),
                text: text.to_string(),
                origin: "manual".to_string(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        };
        self.state
            .write()
            .memories
            .entry(agent_id.to_string())
            .or_default()
            .push(rec.clone());
        self.persist()?;
        Ok(rec)
    }

    pub fn delete(&self, agent_id: &str, mem_id: &str) -> Result<bool, String> {
        let mut st = self.state.write();
        let Some(list) = st.memories.get_mut(agent_id) else {
            return Ok(false);
        };
        let before = list.len();
        list.retain(|m| m.entry.id != mem_id);
        let removed = list.len() != before;
        drop(st);
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    // --- Skills ---
    pub fn list_skills(&self, agent_id: &str) -> Result<Vec<FusionSkillRecord>, String> {
        Ok(self
            .state
            .read()
            .skills
            .iter()
            .filter(|s| s.agent_id == agent_id)
            .cloned()
            .collect())
    }

    pub fn save_skill(&self, input: SaveSkillInput) -> Result<FusionSkillRecord, String> {
        let mut st = self.state.write();
        st.skills
            .retain(|s| !(s.agent_id == input.agent_id && s.slug == input.slug));
        let rec = FusionSkillRecord {
            skill_id: format!("skill-{}", uuid::Uuid::new_v4().simple()),
            agent_id: input.agent_id,
            slug: input.slug,
            name: input.name,
            description: input.description,
            instructions: input.instructions,
            enabled: input.enabled.unwrap_or(true),
        };
        st.skills.push(rec.clone());
        drop(st);
        self.persist()?;
        Ok(rec)
    }

    pub fn save_skill_simple(
        &self,
        agent_id: &str,
        slug: &str,
        name: &str,
        description: &str,
        instructions: &str,
    ) -> Result<FusionSkillRecord, String> {
        self.save_skill(SaveSkillInput {
            agent_id: agent_id.to_string(),
            slug: slug.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            instructions: instructions.to_string(),
            triggers: Vec::new(),
            tools: Vec::new(),
            origin: Some("marketplace".to_string()),
            enabled: Some(true),
        })
    }

    pub fn remove_skill(&self, agent_id: &str, slug: &str) {
        self.state
            .write()
            .skills
            .retain(|s| !(s.agent_id == agent_id && s.slug == slug));
        if let Err(err) = self.persist() {
            eprintln!(
                "[FabushiDesktop][ERROR][bot_fusion_runtime] failed to persist skill removal agent_id={agent_id} slug={slug} error={err}"
            );
        }
    }

    pub fn set_skill_enabled(
        &self,
        agent_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        for s in &mut self.state.write().skills {
            if s.agent_id == agent_id && (s.skill_id == skill_id || s.slug == skill_id) {
                s.enabled = enabled;
            }
        }
        self.persist()?;
        Ok(())
    }

    // --- MCP & Local Connectors ---
    pub fn list_servers(&self) -> Result<Vec<McpServerConfig>, String> {
        Ok(self.state.read().mcp_servers.clone())
    }

    pub fn save_server(&self, cfg: McpServerConfig) -> Result<(), String> {
        {
            let mut state = self.state.write();
            if let Some(existing) = state.mcp_servers.iter_mut().find(|s| s.id == cfg.id) {
                *existing = cfg;
            } else {
                state.mcp_servers.push(cfg);
            }
        }
        self.persist()
    }

    pub fn remove_server(&self, server_id: &str) -> Result<bool, String> {
        let removed = {
            let mut state = self.state.write();
            let before = state.mcp_servers.len();
            state.mcp_servers.retain(|s| s.id != server_id);
            state.mcp_server_access.remove(server_id);
            state.mcp_servers.len() != before
        };
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn list_server_access(&self) -> BTreeMap<String, Vec<String>> {
        self.state.read().mcp_server_access.clone()
    }

    pub fn set_server_agent_access(
        &self,
        server_id: &str,
        agent_id: &str,
        enabled: bool,
    ) -> Result<Vec<String>, String> {
        let updated = {
            let mut state = self.state.write();
            let list = state
                .mcp_server_access
                .entry(server_id.to_string())
                .or_default();
            if enabled {
                if !list.iter().any(|a| a == agent_id) {
                    list.push(agent_id.to_string());
                }
            } else {
                list.retain(|a| a != agent_id);
            }
            list.clone()
        };
        self.persist()?;
        Ok(updated)
    }

    pub fn list_local_connections(
        &self,
    ) -> Vec<gpui_telegram_proto::marketplace::MarketplaceConnectionDto> {
        self.state.read().local_marketplace_connections.clone()
    }

    pub fn upsert_local_connection(
        &self,
        conn: gpui_telegram_proto::marketplace::MarketplaceConnectionDto,
    ) -> Result<(), String> {
        {
            let mut state = self.state.write();
            if let Some(existing) = state
                .local_marketplace_connections
                .iter_mut()
                .find(|c| c.app_id == conn.app_id)
            {
                *existing = conn;
            } else {
                state.local_marketplace_connections.push(conn);
            }
        }
        self.persist()
    }

    pub fn remove_local_connection(&self, app_id: &str) -> Result<(), String> {
        let removed = {
            let mut state = self.state.write();
            let before = state.local_marketplace_connections.len();
            state
                .local_marketplace_connections
                .retain(|c| c.app_id != app_id);
            state.local_marketplace_connections.len() != before
        };
        if removed {
            self.persist()?;
        }
        Ok(())
    }

    pub fn save_local_connector_secret(&self, key: &str, secret: &str) -> Result<(), String> {
        {
            let mut state = self.state.write();
            if secret.trim().is_empty() {
                state.local_connector_secrets.remove(key);
            } else {
                state
                    .local_connector_secrets
                    .insert(key.to_string(), secret.to_string());
            }
        }
        self.persist()
    }

    pub fn get_local_connector_secret(&self, key: &str) -> Option<String> {
        self.state.read().local_connector_secrets.get(key).cloned()
    }

    pub fn remove_local_connector_secret(&self, key: &str) -> Result<(), String> {
        let removed = self
            .state
            .write()
            .local_connector_secrets
            .remove(key)
            .is_some();
        if removed {
            self.persist()?;
        }
        Ok(())
    }

    // --- Routines ---
    pub fn list_routines(
        &self,
        owner_id: &str,
        _is_channel: bool,
    ) -> Result<Vec<FusionRoutineRecord>, String> {
        Ok(self
            .state
            .read()
            .routines
            .iter()
            .filter(|r| r.owner_id == owner_id)
            .cloned()
            .collect())
    }

    pub fn save_routine(&self, req: RoutineSaveRequest) -> Result<FusionRoutineRecord, String> {
        let id = req
            .routine_id
            .unwrap_or_else(|| format!("routine-{}", uuid::Uuid::new_v4().simple()));
        let rec = FusionRoutineRecord {
            id: id.clone(),
            owner_id: req.owner_id,
            name: req.name,
            instruction: req.instruction,
            timezone: req.timezone,
            active: req.active,
            trigger: FusionRoutineTrigger {
                schedule: req.schedule.unwrap_or(RoutineSchedule::Daily {
                    time: "09:00".to_string(),
                }),
            },
            limit_policy: Some(req.limit_policy),
            missed_policy: Some(req.missed_policy),
            run_in: Some(req.run_in),
        };
        let mut st = self.state.write();
        st.routines.retain(|r| r.id != id);
        st.routines.push(rec.clone());
        drop(st);
        self.persist()?;
        Ok(rec)
    }

    pub fn run_routine(&self, req: RoutineRunRequest) -> Result<RoutineRunOutcome, String> {
        if req.owner_id.trim().is_empty() || req.routine_id.trim().is_empty() {
            return Err("invalid_routine_request: owner_id and routine_id must be non-empty".to_string());
        }
        let routine = self
            .state
            .read()
            .routines
            .iter()
            .find(|r| r.id == req.routine_id && r.owner_id == req.owner_id)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "routine_not_found: routine '{}' not found for owner '{}'",
                    req.routine_id, req.owner_id
                )
            })?;

        if let Some(ref executor) = self.routine_executor {
            return executor.run_routine(&routine, &req);
        }

        eprintln!(
            "[FabushiDesktop][WARN][bot_fusion_runtime] routine execution unavailable (no executor configured) owner_id={} routine_id={} routine_name={}",
            req.owner_id, routine.id, routine.name
        );
        Err(format!(
            "routine_executor_unavailable: routine '{}' ('{}') cannot run locally without a configured Fabushi harness scheduler/LLM executor",
            routine.id, routine.name
        ))
    }

    // --- Workflows ---
    pub fn list_workflows(&self) -> Result<Vec<WorkflowSummaryRecord>, String> {
        Ok(self
            .state
            .read()
            .workflows
            .iter()
            .map(|w| w.summary.clone())
            .collect())
    }

    pub fn list_workflow_details(&self) -> Result<Vec<WorkflowDetailRecord>, String> {
        Ok(self.state.read().workflows.clone())
    }

    pub fn list_workflow_summaries(&self) -> Result<Vec<WorkflowSummary>, String> {
        Ok(self
            .state
            .read()
            .workflows
            .iter()
            .map(|w| w.summary.to_contract_summary())
            .collect())
    }

    pub fn get_workflow(&self, wf_id: &str) -> Result<Option<WorkflowDetailRecord>, String> {
        Ok(self
            .state
            .read()
            .workflows
            .iter()
            .find(|w| w.summary.id == wf_id)
            .cloned())
    }

    pub fn create_workflow(
        &self,
        title: String,
        graph: Option<WorkflowGraph>,
        paused: Option<bool>,
    ) -> Result<WorkflowDetailRecord, String> {
        let now = chrono::Utc::now().to_rfc3339();
        let id = format!("wf-{}", uuid::Uuid::new_v4().simple());
        let graph = graph.unwrap_or_default();
        let steps = graph.nodes.iter().filter(|n| n.kind.is_step()).count() as u32;
        let detail = WorkflowDetailRecord {
            summary: WorkflowSummaryRecord {
                id: id.clone(),
                title: if title.trim().is_empty() {
                    "Untitled workflow".to_string()
                } else {
                    title
                },
                steps,
                updated_at: now.clone(),
                last_run: None,
                paused: paused.filter(|p| *p),
            },
            graph: graph.clone(),
            revision: 1,
        };
        let mut st = self.state.write();
        st.workflows.insert(0, detail.clone());
        st.workflow_versions.insert(
            id,
            vec![StoredWorkflowVersion {
                id: format!("ver-{}", uuid::Uuid::new_v4().simple()),
                revision: 1,
                kind: WorkflowVersionKind::Auto,
                at: now,
                graph,
            }],
        );
        drop(st);
        self.persist()?;
        Ok(detail)
    }

    pub fn rename_workflow(
        &self,
        wf_id: &str,
        title: String,
    ) -> Result<WorkflowDetailRecord, String> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err("workflow title cannot be empty".to_string());
        }
        let now = chrono::Utc::now().to_rfc3339();
        let mut st = self.state.write();
        let wf = st
            .workflows
            .iter_mut()
            .find(|w| w.summary.id == wf_id)
            .ok_or_else(|| format!("workflow '{wf_id}' not found"))?;
        wf.summary.title = trimmed.to_string();
        wf.summary.updated_at = now;
        wf.revision = wf.revision.saturating_add(1);
        let cloned = wf.clone();
        drop(st);
        self.persist()?;
        Ok(cloned)
    }

    pub fn set_workflow_paused(
        &self,
        wf_id: &str,
        paused: bool,
    ) -> Result<WorkflowDetailRecord, String> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut st = self.state.write();
        let wf = st
            .workflows
            .iter_mut()
            .find(|w| w.summary.id == wf_id)
            .ok_or_else(|| format!("workflow '{wf_id}' not found"))?;
        wf.summary.paused = paused.then_some(true);
        wf.summary.updated_at = now;
        let cloned = wf.clone();
        drop(st);
        self.persist()?;
        Ok(cloned)
    }

    pub fn delete_workflow(&self, wf_id: &str) -> Result<bool, String> {
        let mut st = self.state.write();
        let before = st.workflows.len();
        st.workflows.retain(|w| w.summary.id != wf_id);
        let removed = st.workflows.len() != before;
        if removed {
            st.workflow_versions.remove(wf_id);
            st.workflow_run_counters.remove(wf_id);
            st.workflow_runs.retain(|_, r| r.workflow_id != wf_id);
        }
        drop(st);
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn list_workflow_versions(&self, wf_id: &str) -> Result<Vec<StoredWorkflowVersion>, String> {
        Ok(self
            .state
            .read()
            .workflow_versions
            .get(wf_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn workflow_version_graph(
        &self,
        wf_id: &str,
        version_id: &str,
    ) -> Result<Option<WorkflowGraph>, String> {
        Ok(self
            .state
            .read()
            .workflow_versions
            .get(wf_id)
            .and_then(|list| list.iter().find(|v| v.id == version_id))
            .map(|v| v.graph.clone()))
    }

    pub fn restore_workflow_version(
        &self,
        wf_id: &str,
        version_id: &str,
    ) -> Result<WorkflowDetailRecord, String> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut st = self.state.write();
        let target_graph = st
            .workflow_versions
            .get(wf_id)
            .and_then(|list| list.iter().find(|v| v.id == version_id))
            .map(|v| v.graph.clone())
            .ok_or_else(|| format!("workflow version '{version_id}' not found"))?;
        let wf = st
            .workflows
            .iter_mut()
            .find(|w| w.summary.id == wf_id)
            .ok_or_else(|| format!("workflow '{wf_id}' not found"))?;
        wf.graph = target_graph.clone();
        wf.summary.steps = target_graph.nodes.iter().filter(|n| n.kind.is_step()).count() as u32;
        wf.summary.updated_at = now.clone();
        wf.revision = wf.revision.saturating_add(1);
        let next_rev = wf.revision;
        let cloned = wf.clone();
        let versions = st.workflow_versions.entry(wf_id.to_string()).or_default();
        versions.insert(
            0,
            StoredWorkflowVersion {
                id: format!("ver-{}", uuid::Uuid::new_v4().simple()),
                revision: next_rev,
                kind: WorkflowVersionKind::Restore,
                at: now,
                graph: target_graph,
            },
        );
        versions.truncate(WORKFLOW_MAX_VERSIONS);
        drop(st);
        self.persist()?;
        Ok(cloned)
    }

    pub fn list_workflow_runs(
        &self,
        wf_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkflowRunHistoryRecord>, String> {
        let st = self.state.read();
        let mut runs: Vec<WorkflowRunHistoryRecord> = st
            .workflow_runs
            .values()
            .filter(|r| r.workflow_id == wf_id)
            .map(|r| WorkflowRunHistoryRecord {
                run_id: r.run_id.clone(),
                workflow_id: r.workflow_id.clone(),
                number: r.number.max(1),
                status: r.status.clone(),
                started_at: r.started_at.clone(),
                ended_at: r.ended_at.clone(),
                steps: r.steps.clone(),
            })
            .collect();
        runs.sort_by(|a, b| {
            b.number
                .cmp(&a.number)
                .then_with(|| b.started_at.cmp(&a.started_at))
        });
        if limit > 0 && runs.len() > limit {
            runs.truncate(limit);
        }
        Ok(runs)
    }

    pub fn save_workflow(&self, req: WorkflowSaveRequest) -> Result<WorkflowSaveResult, String> {
        let now = chrono::Utc::now().to_rfc3339();
        let id = req
            .workflow_id
            .unwrap_or_else(|| format!("wf-{}", uuid::Uuid::new_v4().simple()));
        let node_count = req.graph.nodes.len();
        let step_count = req.graph.nodes.iter().filter(|n| n.kind.is_step()).count() as u32;
        let mut st = self.state.write();
        let existing_pos = st.workflows.iter().position(|w| w.summary.id == id);
        let (prev_last_run, prev_paused, next_rev) = if let Some(pos) = existing_pos {
            let prev = &st.workflows[pos];
            (
                prev.summary.last_run.clone(),
                prev.summary.paused,
                prev.revision.saturating_add(1).max(1),
            )
        } else {
            (None, None, 1)
        };
        let detail = WorkflowDetailRecord {
            summary: WorkflowSummaryRecord {
                id: id.clone(),
                title: req.title,
                steps: step_count,
                updated_at: now.clone(),
                last_run: prev_last_run,
                paused: prev_paused,
            },
            graph: req.graph.clone(),
            revision: next_rev,
        };
        if let Some(pos) = existing_pos {
            st.workflows[pos] = detail;
        } else {
            st.workflows.insert(0, detail);
        }
        let versions = st.workflow_versions.entry(id.clone()).or_default();
        let should_snapshot = versions.first().is_none_or(|v| v.graph != req.graph);
        if should_snapshot {
            versions.insert(
                0,
                StoredWorkflowVersion {
                    id: format!("ver-{}", uuid::Uuid::new_v4().simple()),
                    revision: next_rev,
                    kind: WorkflowVersionKind::Auto,
                    at: now,
                    graph: req.graph,
                },
            );
            versions.truncate(WORKFLOW_MAX_VERSIONS);
        }
        drop(st);
        self.persist()?;
        Ok(WorkflowSaveResult {
            workflow_id: id,
            node_count,
            revision: next_rev,
        })
    }

    pub fn run_workflow(&self, req: WorkflowRunRequest) -> Result<WorkflowRunOutcome, String> {
        let detail = self
            .get_workflow(&req.workflow_id)?
            .ok_or_else(|| format!("workflow '{}' not found", req.workflow_id))?;
        let now = chrono::Utc::now().to_rfc3339();
        let run_id = req
            .run_id
            .clone()
            .unwrap_or_else(|| format!("wfrun-{}", uuid::Uuid::new_v4().simple()));

        let (is_new_run, mut run) = {
            let mut st = self.state.write();
            let is_new = !st.workflow_runs.contains_key(&run_id);
            let run_number = if is_new {
                let counter = st
                    .workflow_run_counters
                    .entry(detail.summary.id.clone())
                    .or_insert(0);
                *counter = counter.saturating_add(1);
                *counter
            } else {
                st.workflow_runs
                    .get(&run_id)
                    .map(|r| r.number)
                    .unwrap_or(1)
            };
            let existing_or_new = st
                .workflow_runs
                .get(&run_id)
                .cloned()
                .unwrap_or_else(|| StoredFusionWorkflowRun {
                    run_id: run_id.clone(),
                    workflow_id: detail.summary.id.clone(),
                    number: run_number,
                    graph: detail.graph.clone(),
                    payload: req.payload.clone(),
                    status: "running".to_string(),
                    started_at: now.clone(),
                    ended_at: None,
                    steps: Vec::new(),
                    pending_approval_node: None,
                    condition_results: BTreeMap::new(),
                });
            (is_new, existing_or_new)
        };

        if let Some(ref approved_id) = req.approve_node {
            if let Some(step) = run
                .steps
                .iter_mut()
                .find(|s| s.node_id == *approved_id && s.status.eq_ignore_ascii_case("approval"))
            {
                step.status = "done".to_string();
                step.output = Some("approved".to_string());
            }
        }
        if let Some(ref rejected_id) = req.reject_node {
            if let Some(step) = run
                .steps
                .iter_mut()
                .find(|s| s.node_id == *rejected_id && s.status.eq_ignore_ascii_case("approval"))
            {
                step.status = "rejected".to_string();
                step.output = Some("rejected".to_string());
            }
        }

        advance_workflow_run(
            &mut run,
            req.approve_node.as_deref(),
            req.reject_node.as_deref(),
            self.workflow_executor.as_deref(),
        );
        if run.pending_approval_node.is_none() {
            run.ended_at = Some(chrono::Utc::now().to_rfc3339());
        }

        let outcome = run.to_outcome();
        let finished_at = run.ended_at.clone().unwrap_or_else(|| now.clone());
        {
            let mut st = self.state.write();
            if let Some(wf) = st
                .workflows
                .iter_mut()
                .find(|w| w.summary.id == detail.summary.id)
            {
                wf.summary.last_run = Some(WorkflowLastRun {
                    status: run.status.clone(),
                    at: finished_at.clone(),
                });
                wf.summary.updated_at = finished_at;
            }
            if is_new_run {
                let versions = st
                    .workflow_versions
                    .entry(detail.summary.id.clone())
                    .or_default();
                if versions.first().is_none_or(|v| {
                    v.kind != WorkflowVersionKind::Run || v.revision != detail.revision
                }) {
                    versions.insert(
                        0,
                        StoredWorkflowVersion {
                            id: format!("ver-{}", uuid::Uuid::new_v4().simple()),
                            revision: detail.revision.max(1),
                            kind: WorkflowVersionKind::Run,
                            at: now,
                            graph: detail.graph.clone(),
                        },
                    );
                    versions.truncate(WORKFLOW_MAX_VERSIONS);
                }
            }
            st.workflow_runs.insert(run_id, run);
        }
        self.persist()?;
        Ok(outcome)
    }

    pub fn decide_approval(
        &self,
        run_id: &str,
        node_id: &str,
        approve: bool,
    ) -> Result<WorkflowRunOutcome, String> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut run = {
            let st = self.state.read();
            st.workflow_runs
                .get(run_id)
                .cloned()
                .ok_or_else(|| format!("workflow run '{run_id}' not found"))?
        };

        let target = run
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.node_id == node_id && s.status.eq_ignore_ascii_case("approval"))
            .ok_or_else(|| {
                format!("no approval step matching '{node_id}' awaiting approval in run '{run_id}'")
            })?;

        if approve {
            target.status = "done".to_string();
            target.output = Some("approved".to_string());
            advance_workflow_run(&mut run, None, None, self.workflow_executor.as_deref());
        } else {
            target.status = "rejected".to_string();
            target.output = Some("rejected".to_string());
            run.pending_approval_node = None;
            run.status = "rejected".to_string();
        }
        if run.pending_approval_node.is_none() {
            run.ended_at = Some(now.clone());
        }

        let workflow_id = run.workflow_id.clone();
        let final_status = run.status.clone();
        let outcome = run.to_outcome();
        {
            let mut st = self.state.write();
            if let Some(wf) = st
                .workflows
                .iter_mut()
                .find(|w| w.summary.id == workflow_id)
            {
                wf.summary.last_run = Some(WorkflowLastRun {
                    status: final_status,
                    at: now.clone(),
                });
                wf.summary.updated_at = now;
            }
            st.workflow_runs.insert(run_id.to_string(), run);
        }
        self.persist()?;
        Ok(outcome)
    }

    // --- Scheduler / Queue ---
    pub fn queue_list(&self, agent_id: &str) -> Result<FusionQueueList, String> {
        Ok(self
            .state
            .read()
            .queues
            .get(agent_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn queue_add(&self, input: QueueAddInput) -> Result<FusionQueueItem, String> {
        let mut st = self.state.write();
        let q = st.queues.entry(input.agent_id).or_default();
        let pos = (q.items.len() + 1) as u32;
        let item = FusionQueueItem {
            delivery_id: format!("del-{}", uuid::Uuid::new_v4().simple()),
            text: input.text,
            status: QueueDeliveryStatus::Queued,
            sender: input.sender.unwrap_or(QueueSender::User),
            position: Some(pos),
            steered: false,
            created_at: chrono::Utc::now().to_rfc3339(),
            turn_id: None,
        };
        q.items.push(item.clone());
        drop(st);
        self.persist()?;
        Ok(item)
    }

    pub fn queue_pause(&self, agent_id: &str) -> Result<(), String> {
        self.state
            .write()
            .queues
            .entry(agent_id.to_string())
            .or_default()
            .paused = true;
        self.persist()?;
        Ok(())
    }

    pub fn queue_resume(&self, agent_id: &str) -> Result<(), String> {
        self.state
            .write()
            .queues
            .entry(agent_id.to_string())
            .or_default()
            .paused = false;
        self.persist()?;
        Ok(())
    }

    pub fn queue_cancel(&self, agent_id: &str, delivery_id: &str) -> Result<(), String> {
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(agent_id) {
            q.items.retain(|it| it.delivery_id != delivery_id);
        }
        drop(st);
        self.persist()?;
        Ok(())
    }

    pub fn complete_active_turn(&self, agent_id: &str, _turn_id: &str) -> Result<(), String> {
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(agent_id) {
            q.active_turn_id = None;
        }
        drop(st);
        self.persist()?;
        Ok(())
    }

    pub fn queue_reorder(
        &self,
        agent_id: &str,
        ids: &[String],
        _expected_rev: Option<u64>,
    ) -> Result<(), String> {
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(agent_id) {
            let mut by_id: HashMap<String, FusionQueueItem> =
                HashMap::with_capacity(q.items.len());
            let mut original_order: Vec<String> = Vec::with_capacity(q.items.len());
            for item in q.items.drain(..) {
                original_order.push(item.delivery_id.clone());
                by_id.insert(item.delivery_id.clone(), item);
            }
            let mut reordered = Vec::with_capacity(original_order.len());
            for id in ids {
                if let Some(item) = by_id.remove(id) {
                    reordered.push(item);
                }
            }
            for id in original_order {
                if let Some(item) = by_id.remove(&id) {
                    reordered.push(item);
                }
            }
            for (i, item) in reordered.iter_mut().enumerate() {
                item.position = Some((i + 1) as u32);
            }
            q.items = reordered;
        }
        drop(st);
        self.persist()?;
        Ok(())
    }

    pub fn queue_steer(&self, input: QueueSteerInput) -> Result<QueueSteerOutcome, String> {
        if input.routine_turn {
            return Ok(QueueSteerOutcome {
                steered: false,
                steer_refused: true,
                reason: Some("Cannot steer during routine turn".to_string()),
            });
        }
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(&input.agent_id) {
            if let Some(item) = q
                .items
                .iter_mut()
                .find(|it| it.delivery_id == input.delivery_id)
            {
                item.steered = true;
            }
        }
        drop(st);
        self.persist()?;
        Ok(QueueSteerOutcome {
            steered: true,
            steer_refused: false,
            reason: None,
        })
    }

    pub fn ask_side_question(
        &self,
        input: SideQuestionInput,
    ) -> Result<SideQuestionOutcome, String> {
        if input.question.trim().is_empty() {
            return Err("side_question_invalid: question must be non-empty".to_string());
        }
        if let Some(ref executor) = self.side_question_executor {
            return executor.answer_side_question(&input);
        }
        eprintln!(
            "[FabushiDesktop][WARN][bot_fusion_runtime] side-question execution unavailable (no executor configured) agent_id={}",
            input.agent_id
        );
        Err(
            "side_question_executor_unavailable: no live Fabushi LLM provider configured for ephemeral side-questions"
                .to_string(),
        )
    }

    pub fn branch_thread(&self, input: BranchThreadInput) -> Result<BranchThreadOutcome, String> {
        if input.agent_id.trim().is_empty() {
            return Err("branch_thread_invalid: agent_id must be non-empty".to_string());
        }
        let thread_id = format!("branch-{}", uuid::Uuid::new_v4().simple());
        let cloned_messages = if input.message_id.trim().is_empty() {
            0
        } else {
            1
        };
        self.state.write().branches.push(StoredFusionThreadBranch {
            thread_id: thread_id.clone(),
            agent_id: input.agent_id,
            source_message_id: input.message_id,
            request_id: input.request_id,
            source_task_id: input.source_task_id,
            title: input.title,
            created_at: chrono::Utc::now().to_rfc3339(),
        });
        self.persist()?;
        Ok(BranchThreadOutcome {
            thread_id,
            cloned_messages,
        })
    }
}

fn quarantine_corrupt_state_file(state_path: &Path) -> Result<PathBuf, String> {
    let ts_ms = chrono::Utc::now().timestamp_millis();
    let seq = FUSION_ATOMIC_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file_name = state_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("fabushi-fusion-state.json");
    let parent = state_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let mut candidate = parent.join(format!("{file_name}.corrupt.{ts_ms}"));
    if candidate.exists() {
        candidate = parent.join(format!("{file_name}.corrupt.{ts_ms}.{seq}"));
    }
    std::fs::rename(state_path, &candidate).map_err(|e| {
        eprintln!(
            "[FabushiDesktop][ERROR][bot_fusion_runtime] P0: failed to quarantine corrupt state file path={} backup={} error={e}",
            state_path.display(),
            candidate.display()
        );
        format!(
            "failed to quarantine corrupt Fabushi Bot Fusion state '{}' to '{}': {e}",
            state_path.display(),
            candidate.display()
        )
    })?;
    Ok(candidate)
}

/// Thin wrapper preserving `AgentMemoryStore::new(rt.database().clone())` calls in `shell_bot_fusion.rs`.
pub struct AgentMemoryStore {
    rt: FabushiBotFusionRuntime,
}

impl AgentMemoryStore {
    pub fn new(rt: FabushiBotFusionRuntime) -> Self {
        Self { rt }
    }

    pub fn list(&self, agent_id: &str) -> Result<Vec<FusionMemoryRecord>, String> {
        self.rt.list(agent_id)
    }

    pub fn create_manual(&self, agent_id: &str, text: &str) -> Result<FusionMemoryRecord, String> {
        self.rt.create_manual(agent_id, text)
    }

    pub fn delete(&self, agent_id: &str, mem_id: &str) -> Result<bool, String> {
        self.rt.delete(agent_id, mem_id)
    }
}

impl StoredFusionWorkflowRun {
    fn to_outcome(&self) -> WorkflowRunOutcome {
        WorkflowRunOutcome {
            run_id: self.run_id.clone(),
            status: self.status.clone(),
            steps: self.steps.clone(),
            pending_approval_node: self.pending_approval_node.clone(),
        }
    }
}

fn workflow_field_text<'a>(node: &'a WorkflowNode, key: &str) -> Option<&'a str> {
    match node.fields.get(key) {
        Some(WorkflowFieldValue::Text(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

fn evaluate_deterministic_condition(
    node: &WorkflowNode,
    upstream_out: Option<&str>,
    run: &StoredFusionWorkflowRun,
) -> Option<Result<bool, String>> {
    if let Some(pred_json) = workflow_field_text(node, "predicate_json") {
        let pred: fabushi_harness::workflows::PredicateExpr = match serde_json::from_str(pred_json) {
            Ok(p) => p,
            Err(err) => {
                return Some(Err(format!(
                    "invalid condition predicate_json on node '{}': {err}",
                    node.id
                )));
            }
        };
        let mut step_outputs: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for s in &run.steps {
            step_outputs.insert(
                s.node_id.clone(),
                serde_json::Value::String(s.output.clone().unwrap_or_default()),
            );
        }
        let trigger_val = serde_json::Value::String(run.payload.clone().unwrap_or_default());
        let empty_map: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let no_secrets = |_: &str| -> Option<String> { None };
        let eval_ctx = fabushi_harness::workflows::EvalContext {
            trigger: &trigger_val,
            steps: &step_outputs,
            locals: &empty_map,
            kv: &empty_map,
            item: None,
            secret_resolver: &no_secrets,
        };
        return Some(Ok(fabushi_harness::workflows::eval_predicate(
            &pred, &eval_ctx,
        )));
    }
    let subject = upstream_out
        .or(run.payload.as_deref())
        .unwrap_or_default();
    if let Some(expected) = workflow_field_text(node, "equals") {
        return Some(Ok(subject.trim() == expected));
    }
    if let Some(needle) = workflow_field_text(node, "contains") {
        return Some(Ok(subject.contains(needle)));
    }
    if matches!(
        node.fields.get("non_empty"),
        Some(WorkflowFieldValue::Bool(true))
    ) {
        return Some(Ok(!subject.trim().is_empty()));
    }
    None
}

fn advance_workflow_run(
    run: &mut StoredFusionWorkflowRun,
    approve_node: Option<&str>,
    reject_node: Option<&str>,
    executor: Option<&dyn WorkflowStepExecutor>,
) {
    let nodes: Vec<WorkflowNode> = run.graph.nodes.clone();
    let edges: Vec<WorkflowEdge> = run.graph.edges.clone();
    let node_by_id: HashMap<&str, &WorkflowNode> =
        nodes.iter().map(|n| (n.id.as_str(), n)).collect();

    let mut incoming: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
    for edge in &edges {
        if node_by_id.contains_key(edge.from.as_str()) && node_by_id.contains_key(edge.to.as_str())
        {
            incoming.entry(edge.to.as_str()).or_default().push(edge);
        }
    }

    let mut settled: HashMap<String, String> = run
        .steps
        .iter()
        .map(|s| (s.node_id.clone(), s.status.clone()))
        .collect();

    let max_passes = nodes.len().saturating_add(1);
    for _ in 0..max_passes {
        let mut progressed = false;

        for node in &nodes {
            if settled.contains_key(&node.id) {
                continue;
            }

            if !node.kind.is_step() {
                settled.insert(node.id.clone(), "skipped".to_string());
                run.steps.push(WorkflowRunStepOutcome {
                    node_id: node.id.clone(),
                    kind: format!("{:?}", node.kind),
                    status: "skipped".to_string(),
                    output: None,
                    branch: None,
                    error: None,
                });
                progressed = true;
                continue;
            }

            let step_incoming: Vec<&WorkflowEdge> = incoming
                .get(node.id.as_str())
                .map(|list| {
                    list.iter()
                        .copied()
                        .filter(|e| {
                            node_by_id
                                .get(e.from.as_str())
                                .is_some_and(|n| n.kind.is_step())
                        })
                        .collect()
                })
                .unwrap_or_default();

            if !step_incoming.is_empty() {
                let mut waiting_for_upstream = false;
                let mut blocked_by_gate = false;
                let mut any_active_input = false;

                for edge in &step_incoming {
                    let Some(up_status) = settled.get(&edge.from) else {
                        waiting_for_upstream = true;
                        break;
                    };
                    if up_status.eq_ignore_ascii_case("approval")
                        || up_status.eq_ignore_ascii_case("rejected")
                        || up_status.eq_ignore_ascii_case("unavailable")
                        || up_status.eq_ignore_ascii_case("failed")
                    {
                        blocked_by_gate = true;
                        break;
                    }
                    if up_status.eq_ignore_ascii_case("skipped") {
                        continue;
                    }
                    if let Some(branch) = edge.branch {
                        let Some(cond_val) = run.condition_results.get(&edge.from).copied() else {
                            blocked_by_gate = true;
                            break;
                        };
                        let matched = matches!(
                            (branch, cond_val),
                            (WorkflowBranch::Yes, true) | (WorkflowBranch::No, false)
                        );
                        if !matched {
                            continue;
                        }
                    }
                    any_active_input = true;
                }

                if waiting_for_upstream || blocked_by_gate {
                    continue;
                }
                if !any_active_input {
                    settled.insert(node.id.clone(), "skipped".to_string());
                    run.steps.push(WorkflowRunStepOutcome {
                        node_id: node.id.clone(),
                        kind: format!("{:?}", node.kind),
                        status: "skipped".to_string(),
                        output: None,
                        branch: None,
                        error: None,
                    });
                    progressed = true;
                    continue;
                }
            }

            let upstream_out = step_incoming.iter().find_map(|edge| {
                run.steps
                    .iter()
                    .rev()
                    .find(|s| s.node_id == edge.from)
                    .and_then(|s| s.output.clone())
            });
            let mut step_branch = None;

            let (status, output) = match node.kind {
                WorkflowNodeKind::Trigger => (
                    "done".to_string(),
                    run.payload
                        .clone()
                        .or_else(|| workflow_field_text(node, "label").map(str::to_string))
                        .or_else(|| Some("trigger".to_string())),
                ),
                WorkflowNodeKind::Prompt => {
                    if let Some(template) = workflow_field_text(node, "prompt")
                        .or_else(|| workflow_field_text(node, "text"))
                    {
                        let rendered = if let Some(ref payload) = run.payload {
                            template.replace("{{payload}}", payload)
                        } else {
                            template.to_string()
                        };
                        ("done".to_string(), Some(rendered))
                    } else {
                        (
                            "failed".to_string(),
                            Some(format!(
                                "prompt_missing: Prompt node '{}' has empty prompt/text field",
                                node.id
                            )),
                        )
                    }
                }
                WorkflowNodeKind::Condition => {
                    if let Some(eval_res) =
                        evaluate_deterministic_condition(node, upstream_out.as_deref(), run)
                    {
                        match eval_res {
                            Ok(branch_ok) => {
                                run.condition_results.insert(node.id.clone(), branch_ok);
                                step_branch = Some(if branch_ok {
                                    WorkflowBranch::Yes
                                } else {
                                    WorkflowBranch::No
                                });
                                (
                                    "done".to_string(),
                                    Some(if branch_ok { "yes" } else { "no" }.to_string()),
                                )
                            }
                            Err(err) => ("failed".to_string(), Some(err)),
                        }
                    } else if let Some(exec) = executor {
                        match exec.execute_node(
                            node,
                            upstream_out.as_deref(),
                            run.payload.as_deref(),
                        ) {
                            Ok(raw) => {
                                let norm = raw.trim().to_ascii_lowercase();
                                match norm.as_str() {
                                    "true" | "yes" | "1" => {
                                        run.condition_results.insert(node.id.clone(), true);
                                        step_branch = Some(WorkflowBranch::Yes);
                                        ("done".to_string(), Some("yes".to_string()))
                                    }
                                    "false" | "no" | "0" => {
                                        run.condition_results.insert(node.id.clone(), false);
                                        step_branch = Some(WorkflowBranch::No);
                                        ("done".to_string(), Some("no".to_string()))
                                    }
                                    _ => (
                                        "failed".to_string(),
                                        Some(format!(
                                            "condition_invalid_result: expected yes/no/true/false, got '{}'",
                                            raw.trim()
                                        )),
                                    ),
                                }
                            }
                            Err(err) => ("failed".to_string(), Some(err)),
                        }
                    } else {
                        eprintln!(
                            "[FabushiDesktop][WARN][bot_fusion_runtime] workflow condition node unavailable run_id={} workflow_id={} node_id={}",
                            run.run_id, run.workflow_id, node.id
                        );
                        (
                            "unavailable".to_string(),
                            Some(format!(
                                "condition_evaluator_unavailable: Condition node '{}' requires a deterministic predicate (`predicate_json`/`equals`/`contains`/`non_empty`) or a configured Fabushi harness executor",
                                node.id
                            )),
                        )
                    }
                }
                WorkflowNodeKind::Approval => {
                    if approve_node == Some(node.id.as_str()) {
                        ("done".to_string(), Some("approved".to_string()))
                    } else if reject_node == Some(node.id.as_str()) {
                        ("rejected".to_string(), Some("rejected".to_string()))
                    } else {
                        let prompt = workflow_field_text(node, "question")
                            .or_else(|| workflow_field_text(node, "prompt"))
                            .or_else(|| workflow_field_text(node, "title"))
                            .map(str::to_string)
                            .or_else(|| Some("awaiting approval".to_string()));
                        ("approval".to_string(), prompt)
                    }
                }
                WorkflowNodeKind::Output => {
                    if let Some(exec) = executor {
                        if let Some(delivery_res) = exec.deliver_output(
                            node,
                            upstream_out.as_deref(),
                            run.payload.as_deref(),
                        ) {
                            match delivery_res {
                                Ok(out) => {
                                    if let Some(reason) = out.strip_prefix(STEP_SKIPPED_MARKER_PREFIX)
                                    {
                                        let clean = reason.trim();
                                        (
                                            "skipped".to_string(),
                                            (!clean.is_empty()).then(|| clean.to_string()),
                                        )
                                    } else {
                                        ("done".to_string(), Some(out))
                                    }
                                }
                                Err(err) => ("failed".to_string(), Some(err)),
                            }
                        } else {
                            let out = upstream_out
                                .or_else(|| workflow_field_text(node, "label").map(str::to_string))
                                .or_else(|| Some("output".to_string()));
                            ("done".to_string(), out)
                        }
                    } else {
                        let out = upstream_out
                            .or_else(|| workflow_field_text(node, "label").map(str::to_string))
                            .or_else(|| Some("output".to_string()));
                        ("done".to_string(), out)
                    }
                }
                WorkflowNodeKind::Agent
                | WorkflowNodeKind::Llm
                | WorkflowNodeKind::Asset
                | WorkflowNodeKind::Image
                | WorkflowNodeKind::Run => {
                    if let Some(exec) = executor {
                        match exec.execute_node(
                            node,
                            upstream_out.as_deref(),
                            run.payload.as_deref(),
                        ) {
                            Ok(out) => {
                                if let Some(reason) = out.strip_prefix(STEP_SKIPPED_MARKER_PREFIX) {
                                    let clean = reason.trim();
                                    (
                                        "skipped".to_string(),
                                        (!clean.is_empty()).then(|| clean.to_string()),
                                    )
                                } else {
                                    ("done".to_string(), Some(out))
                                }
                            }
                            Err(err) => {
                                eprintln!(
                                    "[FabushiDesktop][WARN][bot_fusion_runtime] workflow step execution failed run_id={} workflow_id={} node_id={} kind={} error={err}",
                                    run.run_id,
                                    run.workflow_id,
                                    node.id,
                                    node.kind.as_str()
                                );
                                ("failed".to_string(), Some(err))
                            }
                        }
                    } else {
                        eprintln!(
                            "[FabushiDesktop][WARN][bot_fusion_runtime] workflow step unavailable (no executor configured) run_id={} workflow_id={} node_id={} kind={}",
                            run.run_id,
                            run.workflow_id,
                            node.id,
                            node.kind.as_str()
                        );
                        (
                            "unavailable".to_string(),
                            Some(format!(
                                "executor_unavailable: '{}' node '{}' cannot execute locally without a configured Fabushi harness execution backend",
                                node.kind.as_str(),
                                node.id
                            )),
                        )
                    }
                }
                WorkflowNodeKind::Text | WorkflowNodeKind::Note | WorkflowNodeKind::Shape => {
                    ("skipped".to_string(), None)
                }
            };

            let step_error = if status == "failed" || status == "unavailable" {
                output.clone()
            } else {
                None
            };
            settled.insert(node.id.clone(), status.clone());
            run.steps.push(WorkflowRunStepOutcome {
                node_id: node.id.clone(),
                kind: format!("{:?}", node.kind),
                status,
                output,
                branch: step_branch,
                error: step_error,
            });
            progressed = true;
        }

        if !progressed {
            break;
        }
    }

    run.pending_approval_node = run
        .steps
        .iter()
        .find(|s| s.status.eq_ignore_ascii_case("approval"))
        .map(|s| s.node_id.clone());

    let non_trigger_steps: Vec<&WorkflowRunStepOutcome> = run
        .steps
        .iter()
        .filter(|s| {
            !s.kind.eq_ignore_ascii_case("trigger")
                && !s.kind.eq_ignore_ascii_case("text")
                && !s.kind.eq_ignore_ascii_case("note")
                && !s.kind.eq_ignore_ascii_case("shape")
        })
        .collect();
    let all_non_trigger_skipped = !non_trigger_steps.is_empty()
        && non_trigger_steps
            .iter()
            .all(|s| s.status.eq_ignore_ascii_case("skipped"));

    run.status = if run.pending_approval_node.is_some() {
        "approval".to_string()
    } else if run
        .steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("failed"))
    {
        "failed".to_string()
    } else if run
        .steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("unavailable"))
    {
        "unavailable".to_string()
    } else if run
        .steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("rejected"))
    {
        "rejected".to_string()
    } else if all_non_trigger_skipped {
        "skipped".to_string()
    } else {
        "completed".to_string()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_ui_specs::contracts::workflows::{WorkflowPoint, WorkflowPortType};

    struct StubWorkflowExecutor;

    impl WorkflowStepExecutor for StubWorkflowExecutor {
        fn execute_node(
            &self,
            node: &WorkflowNode,
            upstream_output: Option<&str>,
            payload: Option<&str>,
        ) -> Result<String, String> {
            Ok(format!(
                "executed:{}:{}:{}",
                node.id,
                upstream_output.unwrap_or("none"),
                payload.unwrap_or("none")
            ))
        }
    }

    struct StubRoutineExecutor;

    impl RoutineStepExecutor for StubRoutineExecutor {
        fn run_routine(
            &self,
            routine: &FusionRoutineRecord,
            _req: &RoutineRunRequest,
        ) -> Result<RoutineRunOutcome, String> {
            Ok(RoutineRunOutcome {
                run_id: format!("exec-{}", routine.id),
                status: "completed".to_string(),
            })
        }
    }

    fn sample_zero_token_approval_graph() -> WorkflowGraph {
        let mut approval_fields = BTreeMap::new();
        approval_fields.insert(
            "title".to_string(),
            WorkflowFieldValue::Text("执行审批".to_string()),
        );
        approval_fields.insert(
            "prompt".to_string(),
            WorkflowFieldValue::Text("确认后继续交付".to_string()),
        );
        WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "n-trigger".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-approval".to_string(),
                    kind: WorkflowNodeKind::Approval,
                    at: WorkflowPoint { x: 200.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: approval_fields,
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-output".to_string(),
                    kind: WorkflowNodeKind::Output,
                    at: WorkflowPoint { x: 400.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e-1".to_string(),
                    from: "n-trigger".to_string(),
                    to: "n-approval".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-2".to_string(),
                    from: "n-approval".to_string(),
                    to: "n-output".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
            ],
            strokes: Vec::new(),
        }
    }

    fn sample_four_node_agent_approval_graph() -> WorkflowGraph {
        let mut approval_fields = BTreeMap::new();
        approval_fields.insert(
            "title".to_string(),
            WorkflowFieldValue::Text("执行审批".to_string()),
        );
        approval_fields.insert(
            "prompt".to_string(),
            WorkflowFieldValue::Text("确认后继续交付".to_string()),
        );
        let mut agent_fields = BTreeMap::new();
        agent_fields.insert(
            "prompt".to_string(),
            WorkflowFieldValue::Text("summarize deployment".to_string()),
        );
        WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "n-trigger".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-approval".to_string(),
                    kind: WorkflowNodeKind::Approval,
                    at: WorkflowPoint { x: 200.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: approval_fields,
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-agent".to_string(),
                    kind: WorkflowNodeKind::Agent,
                    at: WorkflowPoint { x: 400.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: agent_fields,
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-output".to_string(),
                    kind: WorkflowNodeKind::Output,
                    at: WorkflowPoint { x: 600.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e-1".to_string(),
                    from: "n-trigger".to_string(),
                    to: "n-approval".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-2".to_string(),
                    from: "n-approval".to_string(),
                    to: "n-agent".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-3".to_string(),
                    from: "n-agent".to_string(),
                    to: "n-output".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
            ],
            strokes: Vec::new(),
        }
    }

    #[test]
    fn approval_workflow_pauses_at_gate_persists_and_resumes_on_approve() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");
        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Approval Flow".to_string(),
                graph: sample_zero_token_approval_graph(),
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save workflow");

        let paused = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id.clone(),
                run_id: None,
                payload: Some("hello".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run workflow");
        assert_eq!(paused.status, "approval");
        assert_eq!(paused.pending_approval_node.as_deref(), Some("n-approval"));
        assert!(
            paused
                .steps
                .iter()
                .any(|s| s.node_id == "n-approval" && s.status == "approval")
        );
        assert!(
            !paused.steps.iter().any(|s| s.node_id == "n-output"),
            "downstream output node must not execute before approval"
        );

        // Reload from disk to confirm pending run state survives restart.
        let reloaded = FabushiBotFusionRuntime::open(dir.path()).expect("reopen runtime");
        let resumed = reloaded
            .workflows()
            .decide_approval(&paused.run_id, "n-approval", true)
            .expect("approve workflow");
        assert_eq!(resumed.status, "completed");
        assert_eq!(resumed.pending_approval_node, None);
        assert!(
            resumed
                .steps
                .iter()
                .any(|s| s.node_id == "n-output" && s.status == "done")
        );
    }

    #[test]
    fn approval_workflow_rejection_stops_downstream_execution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");
        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Reject Flow".to_string(),
                graph: sample_four_node_agent_approval_graph(),
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save workflow");

        let paused = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id,
                run_id: None,
                payload: None,
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run workflow");
        assert_eq!(paused.pending_approval_node.as_deref(), Some("n-approval"));

        let rejected = rt
            .workflows()
            .decide_approval(&paused.run_id, "n-approval", false)
            .expect("reject workflow");
        assert_eq!(rejected.status, "rejected");
        assert_eq!(rejected.pending_approval_node, None);
        assert!(!rejected.steps.iter().any(|s| s.node_id == "n-agent"));
        assert!(!rejected.steps.iter().any(|s| s.node_id == "n-output"));
    }

    #[test]
    fn agent_workflow_node_never_fakes_done_without_executor_and_runs_when_executor_configured() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");
        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Agent Flow".to_string(),
                graph: sample_four_node_agent_approval_graph(),
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save workflow");

        let paused = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id.clone(),
                run_id: None,
                payload: Some("release-v2".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run paused at approval");
        assert_eq!(paused.status, "approval");

        // Without an executor, approving must mark n-agent `unavailable` (NEVER `done`) and block n-output.
        let unavail = rt
            .workflows()
            .decide_approval(&paused.run_id, "n-approval", true)
            .expect("decide approval");
        assert_eq!(unavail.status, "unavailable");
        let agent_step = unavail
            .steps
            .iter()
            .find(|s| s.node_id == "n-agent")
            .expect("agent step recorded");
        assert_eq!(agent_step.status, "unavailable");
        assert!(
            agent_step
                .output
                .as_deref()
                .is_some_and(|o| o.contains("executor_unavailable"))
        );
        assert!(
            !unavail.steps.iter().any(|s| s.node_id == "n-output"),
            "downstream output must stay blocked when agent step is unavailable"
        );

        // With a real executor wired, a new run executes n-agent genuinely and reaches n-output.
        let rt_exec = rt.with_workflow_executor(Arc::new(StubWorkflowExecutor));
        let paused2 = rt_exec
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id,
                run_id: None,
                payload: Some("release-v2".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run 2");
        let completed = rt_exec
            .workflows()
            .decide_approval(&paused2.run_id, "n-approval", true)
            .expect("approve 2");
        assert_eq!(completed.status, "completed");
        let out_step = completed
            .steps
            .iter()
            .find(|s| s.node_id == "n-output")
            .expect("output step");
        assert_eq!(out_step.status, "done");
        assert_eq!(
            out_step.output.as_deref(),
            Some("executed:n-agent:approved:release-v2")
        );
    }

    #[test]
    fn condition_node_never_defaults_to_true_and_evaluates_real_predicates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");

        // 1. Condition with no predicate & no executor -> unavailable (NOT silently true!)
        let empty_cond_graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "n-trigger".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-cond".to_string(),
                    kind: WorkflowNodeKind::Condition,
                    at: WorkflowPoint { x: 200.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-yes".to_string(),
                    kind: WorkflowNodeKind::Output,
                    at: WorkflowPoint { x: 400.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e-1".to_string(),
                    from: "n-trigger".to_string(),
                    to: "n-cond".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-2".to_string(),
                    from: "n-cond".to_string(),
                    to: "n-yes".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: Some(WorkflowBranch::Yes),
                },
            ],
            strokes: Vec::new(),
        };
        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Empty Cond".to_string(),
                graph: empty_cond_graph,
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save");
        let out = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id,
                run_id: None,
                payload: Some("hello".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run");
        assert_eq!(out.status, "unavailable");
        assert!(!out.steps.iter().any(|s| s.node_id == "n-yes"));

        // 2. Condition with deterministic `contains` field branches accurately to `No`.
        let mut cond_fields = BTreeMap::new();
        cond_fields.insert(
            "contains".to_string(),
            WorkflowFieldValue::Text("URGENT".to_string()),
        );
        let det_graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "n-trigger".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-cond".to_string(),
                    kind: WorkflowNodeKind::Condition,
                    at: WorkflowPoint { x: 200.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: cond_fields,
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-yes".to_string(),
                    kind: WorkflowNodeKind::Output,
                    at: WorkflowPoint { x: 400.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-no".to_string(),
                    kind: WorkflowNodeKind::Output,
                    at: WorkflowPoint { x: 400.0, y: 120.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e-1".to_string(),
                    from: "n-trigger".to_string(),
                    to: "n-cond".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-2".to_string(),
                    from: "n-cond".to_string(),
                    to: "n-yes".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: Some(WorkflowBranch::Yes),
                },
                WorkflowEdge {
                    id: "e-3".to_string(),
                    from: "n-cond".to_string(),
                    to: "n-no".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: Some(WorkflowBranch::No),
                },
            ],
            strokes: Vec::new(),
        };
        let saved2 = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Det Cond".to_string(),
                graph: det_graph,
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save det");
        let out2 = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved2.workflow_id,
                run_id: None,
                payload: Some("normal message".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run det");
        assert_eq!(out2.status, "completed");
        assert!(out2.steps.iter().any(|s| s.node_id == "n-yes" && s.status == "skipped"));
        assert!(out2.steps.iter().any(|s| s.node_id == "n-no" && s.status == "done"));
    }

    #[test]
    fn run_routine_rejects_unknown_and_returns_unavailable_without_executor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");

        let missing_err = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "agent-1".to_string(),
                routine_id: "does-not-exist".to_string(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect_err("unknown routine must fail");
        assert!(missing_err.contains("routine_not_found"));

        let saved = rt
            .routines()
            .save_routine(RoutineSaveRequest {
                owner_id: "agent-1".to_string(),
                routine_id: None,
                is_channel: false,
                name: "Morning Digest".to_string(),
                instruction: "Summarize alerts".to_string(),
                timezone: "UTC".to_string(),
                active: true,
                schedule: None,
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Wait,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            })
            .expect("save routine");

        let unavail_err = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "agent-1".to_string(),
                routine_id: saved.id.clone(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect_err("unconfigured routine executor must not fake completed");
        assert!(unavail_err.contains("routine_executor_unavailable"));

        let rt_exec = rt.with_routine_executor(Arc::new(StubRoutineExecutor));
        let ok = rt_exec
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "agent-1".to_string(),
                routine_id: saved.id.clone(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect("configured routine executor succeeds");
        assert_eq!(ok.status, "completed");
        assert_eq!(ok.run_id, format!("exec-{}", saved.id));
    }

    #[test]
    fn corrupt_state_json_is_quarantined_and_never_silently_wiped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_path = dir.path().join("fabushi-fusion-state.json");
        let corrupt_payload = b"{\"agents\":[{\"id\":\"agent-keep-me\", BROKEN_JSON";
        std::fs::write(&state_path, corrupt_payload).expect("write corrupt state");

        let err = match FabushiBotFusionRuntime::open(dir.path()) {
            Ok(_) => panic!("corrupt state JSON must fail-closed instead of resetting to empty"),
            Err(e) => e,
        };
        assert!(err.contains("corrupt Fabushi Bot Fusion state"));
        assert!(err.contains(".corrupt."));
        assert!(
            !state_path.exists(),
            "corrupt original file should have been moved atomically to quarantine backup"
        );

        let backups: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("fabushi-fusion-state.json.corrupt."))
            })
            .collect();
        assert_eq!(backups.len(), 1, "exactly one corrupt backup must be preserved");
        assert_eq!(
            std::fs::read(&backups[0]).expect("read backup"),
            corrupt_payload,
            "quarantined backup must retain the exact corrupt bytes for recovery"
        );
    }

    #[test]
    fn ask_side_question_returns_unavailable_without_executor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");
        let err = rt
            .scheduler()
            .ask_side_question(SideQuestionInput {
                agent_id: "agent-1".to_string(),
                question: "What is ownership?".to_string(),
                task_id: None,
                earlier: Vec::new(),
            })
            .expect_err("must not fake an Ok side question answer");
        assert!(err.contains("side_question_executor_unavailable"));
    }

    #[test]
    fn workflow_crud_versions_pause_and_run_history_persist_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");

        let created = rt
            .workflows()
            .create_workflow("Daily Ops".to_string(), Some(WorkflowGraph::default()), None)
            .expect("create workflow");
        assert_eq!(created.revision, 1);
        assert_eq!(created.summary.steps, 0);

        let renamed = rt
            .workflows()
            .rename_workflow(&created.summary.id, "Daily Ops v2".to_string())
            .expect("rename workflow");
        assert_eq!(renamed.summary.title, "Daily Ops v2");

        let paused = rt
            .workflows()
            .set_workflow_paused(&created.summary.id, true)
            .expect("pause workflow");
        assert_eq!(paused.summary.paused, Some(true));

        let graph = sample_four_node_agent_approval_graph();
        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: Some(created.summary.id.clone()),
                title: "Daily Ops v2".to_string(),
                graph: graph.clone(),
                raw_json_bytes: None,
                allow_loops: true,
                base_revision: Some(renamed.revision),
            })
            .expect("save workflow graph");
        assert!(saved.revision > renamed.revision);

        let versions = rt
            .workflows()
            .list_workflow_versions(&created.summary.id)
            .expect("list versions");
        assert!(versions.len() >= 2);
        let initial_ver_id = versions.last().expect("initial version").id.clone();

        let restored = rt
            .workflows()
            .restore_workflow_version(&created.summary.id, &initial_ver_id)
            .expect("restore initial version");
        assert!(restored.graph.nodes.is_empty());

        // Save graph back, run, and reopen from disk
        rt.workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: Some(created.summary.id.clone()),
                title: "Daily Ops v2".to_string(),
                graph,
                raw_json_bytes: None,
                allow_loops: true,
                base_revision: None,
            })
            .expect("resave graph");
        let _ = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: created.summary.id.clone(),
                run_id: None,
                payload: Some("manual".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("run workflow");

        let reopened = FabushiBotFusionRuntime::open(dir.path()).expect("reopen runtime");
        let summaries = reopened
            .workflows()
            .list_workflow_summaries()
            .expect("list summaries");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].title, "Daily Ops v2");
        assert_eq!(summaries[0].paused, Some(true));
        let runs = reopened
            .workflows()
            .list_workflow_runs(&created.summary.id, 10)
            .expect("list runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].number, 1);

        assert!(
            reopened
                .workflows()
                .delete_workflow(&created.summary.id)
                .expect("delete workflow")
        );
        assert!(
            reopened
                .workflows()
                .list_workflow_summaries()
                .expect("list after delete")
                .is_empty()
        );
    }
}
