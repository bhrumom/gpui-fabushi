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
    WorkflowBranch, WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowLastRun {
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSummaryRecord {
    pub id: String,
    pub title: String,
    pub steps: u32,
    pub last_run: Option<WorkflowLastRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDetailRecord {
    pub summary: WorkflowSummaryRecord,
    pub graph: WorkflowGraph,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunRequest {
    pub workflow_id: String,
    pub run_id: Option<String>,
    pub payload: Option<String>,
    pub approve_node: Option<String>,
    pub reject_node: Option<String>,
    pub condition_mocks: BTreeMap<String, bool>,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunStepOutcome {
    pub node_id: String,
    pub kind: String,
    pub status: String,
    pub output: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunOutcome {
    pub run_id: String,
    pub status: String,
    pub steps: Vec<WorkflowRunStepOutcome>,
    pub pending_approval_node: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFusionWorkflowRun {
    run_id: String,
    workflow_id: String,
    graph: WorkflowGraph,
    payload: Option<String>,
    status: String,
    steps: Vec<WorkflowRunStepOutcome>,
    pending_approval_node: Option<String>,
    #[serde(default)]
    condition_results: BTreeMap<String, bool>,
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
    pub simulate_source_busy: bool,
}

#[derive(Debug, Clone)]
pub struct BranchThreadOutcome {
    pub thread_id: String,
    pub cloned_messages: usize,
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
    workflow_runs: BTreeMap<String, StoredFusionWorkflowRun>,
    queues: BTreeMap<String, FusionQueueList>,
}

#[derive(Clone)]
pub struct FabushiBotFusionRuntime {
    state_path: PathBuf,
    state: Arc<RwLock<PersistedFusionState>>,
}

impl FabushiBotFusionRuntime {
    pub fn open(data_dir: &Path) -> Result<Arc<Self>, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let state_path = data_dir.join("fabushi-fusion-state.json");
        let loaded = std::fs::read(&state_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PersistedFusionState>(&bytes).ok())
            .unwrap_or_default();
        Ok(Arc::new(Self {
            state_path,
            state: Arc::new(RwLock::new(loaded)),
        }))
    }

    fn persist(&self) {
        let snap = self.state.read().clone();
        if let Ok(bytes) = serde_json::to_vec(&snap) {
            let tmp = self.state_path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.state_path);
            }
        }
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
        self.persist();
        Ok(rec)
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
        self.persist();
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
            self.persist();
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
        self.persist();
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
        self.persist();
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
        self.persist();
        Ok(())
    }

    // --- MCP ---
    pub fn list_servers(&self) -> Result<Vec<McpServerConfig>, String> {
        Ok(self.state.read().mcp_servers.clone())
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
        self.persist();
        Ok(rec)
    }

    pub fn run_routine(&self, _req: RoutineRunRequest) -> Result<RoutineRunOutcome, String> {
        Ok(RoutineRunOutcome {
            run_id: format!("run-{}", uuid::Uuid::new_v4().simple()),
            status: "completed".to_string(),
        })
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

    pub fn get_workflow(&self, wf_id: &str) -> Result<Option<WorkflowDetailRecord>, String> {
        Ok(self
            .state
            .read()
            .workflows
            .iter()
            .find(|w| w.summary.id == wf_id)
            .cloned())
    }

    pub fn save_workflow(&self, req: WorkflowSaveRequest) -> Result<WorkflowSaveResult, String> {
        let id = req
            .workflow_id
            .unwrap_or_else(|| format!("wf-{}", uuid::Uuid::new_v4().simple()));
        let node_count = req.graph.nodes.len();
        let detail = WorkflowDetailRecord {
            summary: WorkflowSummaryRecord {
                id: id.clone(),
                title: req.title,
                steps: node_count as u32,
                last_run: None,
            },
            graph: req.graph,
        };
        let mut st = self.state.write();
        st.workflows.retain(|w| w.summary.id != id);
        st.workflows.push(detail);
        drop(st);
        self.persist();
        Ok(WorkflowSaveResult {
            workflow_id: id,
            node_count,
        })
    }

    pub fn run_workflow(&self, req: WorkflowRunRequest) -> Result<WorkflowRunOutcome, String> {
        let detail = self
            .get_workflow(&req.workflow_id)?
            .ok_or_else(|| format!("workflow '{}' not found", req.workflow_id))?;
        let run_id = req
            .run_id
            .clone()
            .unwrap_or_else(|| format!("wfrun-{}", uuid::Uuid::new_v4().simple()));

        let mut st = self.state.write();
        let mut run =
            st.workflow_runs
                .get(&run_id)
                .cloned()
                .unwrap_or_else(|| StoredFusionWorkflowRun {
                    run_id: run_id.clone(),
                    workflow_id: detail.summary.id.clone(),
                    graph: detail.graph.clone(),
                    payload: req.payload.clone(),
                    status: "running".to_string(),
                    steps: Vec::new(),
                    pending_approval_node: None,
                    condition_results: BTreeMap::new(),
                });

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
            &req.condition_mocks,
        );

        let outcome = run.to_outcome();
        if let Some(wf) = st
            .workflows
            .iter_mut()
            .find(|w| w.summary.id == detail.summary.id)
        {
            wf.summary.last_run = Some(WorkflowLastRun {
                status: run.status.clone(),
            });
        }
        st.workflow_runs.insert(run_id, run);
        drop(st);
        self.persist();
        Ok(outcome)
    }

    pub fn decide_approval(
        &self,
        run_id: &str,
        node_id: &str,
        approve: bool,
        mocks: &BTreeMap<String, bool>,
    ) -> Result<WorkflowRunOutcome, String> {
        let mut st = self.state.write();
        let run = st
            .workflow_runs
            .get_mut(run_id)
            .ok_or_else(|| format!("workflow run '{run_id}' not found"))?;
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
            advance_workflow_run(run, None, None, mocks);
        } else {
            target.status = "rejected".to_string();
            target.output = Some("rejected".to_string());
            run.pending_approval_node = None;
            run.status = "rejected".to_string();
        }

        let workflow_id = run.workflow_id.clone();
        let final_status = run.status.clone();
        let outcome = run.to_outcome();
        if let Some(wf) = st
            .workflows
            .iter_mut()
            .find(|w| w.summary.id == workflow_id)
        {
            wf.summary.last_run = Some(WorkflowLastRun {
                status: final_status,
            });
        }
        drop(st);
        self.persist();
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
        self.persist();
        Ok(item)
    }

    pub fn queue_pause(&self, agent_id: &str) -> Result<(), String> {
        self.state
            .write()
            .queues
            .entry(agent_id.to_string())
            .or_default()
            .paused = true;
        self.persist();
        Ok(())
    }

    pub fn queue_resume(&self, agent_id: &str) -> Result<(), String> {
        self.state
            .write()
            .queues
            .entry(agent_id.to_string())
            .or_default()
            .paused = false;
        self.persist();
        Ok(())
    }

    pub fn queue_cancel(&self, agent_id: &str, delivery_id: &str) -> Result<(), String> {
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(agent_id) {
            q.items.retain(|it| it.delivery_id != delivery_id);
        }
        drop(st);
        self.persist();
        Ok(())
    }

    pub fn complete_active_turn(&self, agent_id: &str, _turn_id: &str) -> Result<(), String> {
        let mut st = self.state.write();
        if let Some(q) = st.queues.get_mut(agent_id) {
            q.active_turn_id = None;
        }
        drop(st);
        self.persist();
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
            let mut reordered = Vec::with_capacity(q.items.len());
            for id in ids {
                if let Some(item) = q.items.iter().find(|it| &it.delivery_id == id).cloned() {
                    reordered.push(item);
                }
            }
            for item in &q.items {
                if !reordered.iter().any(|r| r.delivery_id == item.delivery_id) {
                    reordered.push(item.clone());
                }
            }
            for (i, item) in reordered.iter_mut().enumerate() {
                item.position = Some((i + 1) as u32);
            }
            q.items = reordered;
        }
        drop(st);
        self.persist();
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
        self.persist();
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
        Ok(SideQuestionOutcome {
            answer: format!("Side question recorded: {}", input.question.trim()),
        })
    }

    pub fn branch_thread(&self, input: BranchThreadInput) -> Result<BranchThreadOutcome, String> {
        Ok(BranchThreadOutcome {
            thread_id: format!("branch-{}", uuid::Uuid::new_v4().simple()),
            cloned_messages: if input.message_id.is_empty() { 0 } else { 1 },
        })
    }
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

fn advance_workflow_run(
    run: &mut StoredFusionWorkflowRun,
    approve_node: Option<&str>,
    reject_node: Option<&str>,
    condition_mocks: &BTreeMap<String, bool>,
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
                    {
                        blocked_by_gate = true;
                        break;
                    }
                    if up_status.eq_ignore_ascii_case("skipped") {
                        continue;
                    }
                    if let Some(branch) = edge.branch {
                        let cond_val = run
                            .condition_results
                            .get(&edge.from)
                            .copied()
                            .unwrap_or(true);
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
                    });
                    progressed = true;
                    continue;
                }
            }

            let (status, output) = match node.kind {
                WorkflowNodeKind::Trigger => (
                    "done".to_string(),
                    run.payload
                        .clone()
                        .or_else(|| workflow_field_text(node, "label").map(str::to_string))
                        .or_else(|| Some("trigger".to_string())),
                ),
                WorkflowNodeKind::Prompt => (
                    "done".to_string(),
                    workflow_field_text(node, "prompt")
                        .or_else(|| workflow_field_text(node, "text"))
                        .map(str::to_string)
                        .or_else(|| Some("prompt".to_string())),
                ),
                WorkflowNodeKind::Condition => {
                    let branch_ok = condition_mocks.get(&node.id).copied().unwrap_or(true);
                    run.condition_results.insert(node.id.clone(), branch_ok);
                    (
                        "done".to_string(),
                        Some(if branch_ok { "yes" } else { "no" }.to_string()),
                    )
                }
                WorkflowNodeKind::Approval => {
                    if approve_node == Some(node.id.as_str()) {
                        ("done".to_string(), Some("approved".to_string()))
                    } else if reject_node == Some(node.id.as_str()) {
                        ("rejected".to_string(), Some("rejected".to_string()))
                    } else {
                        let prompt = workflow_field_text(node, "prompt")
                            .or_else(|| workflow_field_text(node, "title"))
                            .map(str::to_string)
                            .or_else(|| Some("awaiting approval".to_string()));
                        ("approval".to_string(), prompt)
                    }
                }
                WorkflowNodeKind::Output => {
                    let upstream_out = step_incoming.iter().find_map(|edge| {
                        run.steps
                            .iter()
                            .rev()
                            .find(|s| s.node_id == edge.from)
                            .and_then(|s| s.output.clone())
                    });
                    let out = workflow_field_text(node, "label")
                        .map(str::to_string)
                        .or(upstream_out)
                        .or_else(|| Some("output".to_string()));
                    ("done".to_string(), out)
                }
                WorkflowNodeKind::Agent
                | WorkflowNodeKind::Llm
                | WorkflowNodeKind::Asset
                | WorkflowNodeKind::Image
                | WorkflowNodeKind::Run => {
                    let out = workflow_field_text(node, "prompt")
                        .or_else(|| workflow_field_text(node, "label"))
                        .map(str::to_string)
                        .or_else(|| run.payload.clone())
                        .or_else(|| Some(node.kind.as_str().to_string()));
                    ("done".to_string(), out)
                }
                WorkflowNodeKind::Text | WorkflowNodeKind::Note | WorkflowNodeKind::Shape => {
                    ("skipped".to_string(), None)
                }
            };

            settled.insert(node.id.clone(), status.clone());
            run.steps.push(WorkflowRunStepOutcome {
                node_id: node.id.clone(),
                kind: format!("{:?}", node.kind),
                status,
                output,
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

    run.status = if run.pending_approval_node.is_some() {
        "approval".to_string()
    } else if run
        .steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("rejected"))
    {
        "rejected".to_string()
    } else {
        "completed".to_string()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_ui_specs::contracts::workflows::{WorkflowPoint, WorkflowPortType};

    fn sample_four_node_approval_graph() -> WorkflowGraph {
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
                    id: "n-agent".to_string(),
                    kind: WorkflowNodeKind::Agent,
                    at: WorkflowPoint { x: 200.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "n-approval".to_string(),
                    kind: WorkflowNodeKind::Approval,
                    at: WorkflowPoint { x: 400.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: approval_fields,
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
                    to: "n-agent".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-2".to_string(),
                    from: "n-agent".to_string(),
                    to: "n-approval".to_string(),
                    port_type: WorkflowPortType::Text,
                    branch: None,
                },
                WorkflowEdge {
                    id: "e-3".to_string(),
                    from: "n-approval".to_string(),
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
                graph: sample_four_node_approval_graph(),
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
                condition_mocks: BTreeMap::new(),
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
            .decide_approval(&paused.run_id, "n-approval", true, &BTreeMap::new())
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
                graph: sample_four_node_approval_graph(),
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
                condition_mocks: BTreeMap::new(),
                idempotency_key: None,
            })
            .expect("run workflow");
        assert_eq!(paused.pending_approval_node.as_deref(), Some("n-approval"));

        let rejected = rt
            .workflows()
            .decide_approval(&paused.run_id, "n-approval", false, &BTreeMap::new())
            .expect("reject workflow");
        assert_eq!(rejected.status, "rejected");
        assert_eq!(rejected.pending_approval_node, None);
        assert!(!rejected.steps.iter().any(|s| s.node_id == "n-output"));
    }
}
