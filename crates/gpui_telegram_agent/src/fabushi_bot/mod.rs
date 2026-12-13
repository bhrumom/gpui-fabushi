//! First-Class Fabushi Bot Runtime (`Agent` aggregate) backed by `mahayana-host-runtime`
//! and `fabushi-messaging-core`, absorbing isolated per-Bot Hermes capabilities.
//!
//! Every created or hydrated bot receives:
//! - Validated `agent_id` directory under `<agents_root>/<agent_id>/`
//! - `profile.json` (`SandAgentProfile` with geometric `avatarShape` & `avatarColor`)
//! - `settings.json` (`SandAgentSettings` + preferred model, thinking level, approval mode, toolset preset)
//! - Isolated `HermesEngine` instance (`MEMORY.md`, `USER.md`, `SOUL.md`, `skills/`, `hermes_state.db`,
//!   Honcho, checkpoints, 58+ tools) synced with host LLM provider credentials
//! - Isolated `AcpRunner` (`ProductionTurnAgentOwner` + `SandAgentRunner`)
//! - Teammate collaboration (`render_agent_directory_system_prompt`, `SendToAgent`, `CreateAgent`,
//!   `UpdateAgent`) and mid-session `AgentProfilePromptSnapshot` delta announcements.

use crate::acp::AcpRunner;
use crate::computer::ComputerCloudProvider;
use crate::hermes::browser_session::{
    BrowserAutomationEvent, BrowserAutomationSession, BrowserSessionRegistry,
    OriginAllowAlwaysCallback, OriginApprovalDecision, PendingOriginApproval,
};
use crate::hermes::browser_subagent::{
    BrowserSubagentManager, DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS,
};
use crate::hermes::memory::SoulProfile;
use crate::hermes::security::ApprovalMode;
use crate::hermes::toolsets::{
    AgenticStateBackend, FabushiTeammateHandler, PlatformImBridge, ToolsetId, ToolsetPreset,
};
use crate::hermes::{
    FabushiBotWorkflowAiDriver, FabushiBotWorkflowComputerBackend, FabushiBotWorkflowToolExecutor,
    HermesEngine, HermesEngineConfig, MiniAppStudioHostBridge, WatchRuntime, WatchRuntimeEvent,
    WorkflowRuntimeResolver,
};
use crate::mcp::{McpRegistry, ToolPermissionDock};
use bot_browser::backend::BrowserSessionBackend;
use bot_browser::script_app::{
    AutomationScriptApp, ScriptAppMetadata, ScriptReplayReport, VaultSecretResolver,
};
use bot_browser::types::BotBrowserError;
use browser_policy::OriginPolicyConfig;
use chrono::Utc;
use fabushi_harness::group_coord::GroupWorkspaceBridge;
use fabushi_messaging_core::actor::ActorId;
use fabushi_messaging_core::bot::{BotCommand, BotInvocation, BotProfile, BotRegistry};
use fabushi_messaging_core::conversation::ConversationId;
use fabushi_messaging_core::message::FormattedText;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::miniapp_contracts::{
    BOTFATHER_USER_ID, BotCommandSpec, derive_safe_agent_id, normalize_fabushi_avatar_color,
    normalize_fabushi_avatar_shape,
};
pub use mahayana_host_runtime::agents::agent_messaging::{AgentAddress, AgentGroupAddress};
use mahayana_host_runtime::agents::agent_messaging::{
    build_mentioned_agents_context, render_agent_directory_system_prompt,
};
use mahayana_host_runtime::agents::agent_profile::{
    SandAgentProfile, get_sand_profile_path, read_legacy_profile_avatar_field,
    read_sand_profile_file, write_sand_profile_file,
};
use mahayana_host_runtime::agents::agent_roster::normalize_agent_id;
use mahayana_host_runtime::agents::settings_file::{
    DEFAULT_HIDDEN_FROM_SIDEBAR, DEFAULT_NOTIFY_ON_AGENT_UPDATES, SandAgentSettings,
    get_sand_settings_path, read_sand_settings_file, write_sand_settings_file,
};
use mahayana_host_runtime::runner::sand_agent_profile_prompt::{
    AgentProfileIdentity, AgentProfilePromptSnapshot, normalize_agent_profile_identity,
    persist_announced_agent_profile_snapshot, render_agent_profile_update,
    resolve_agent_profile_prompt_snapshot,
};
use mahayana_host_runtime::storage::agent_paths::assert_valid_sand_agent_id;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tempfile::TempDir;
use tokio::sync::broadcast;

pub const OFFICIAL_DEFAULT_BOT_USER_ID: i64 = 777_000;
pub const OFFICIAL_DEFAULT_AGENT_ID: &str = "fabushi-ai-bot";
pub const ROOM_SESSION_KEY_PREFIX: &str = "group:";

/// Returns Grok Bot's canonical per-agent room session key (`group:<chat_id>`), keeping
/// group chat context strictly isolated from a bot's 1:1 DM session.
pub fn room_session_key(chat_id: i64) -> String {
    format!("{ROOM_SESSION_KEY_PREFIX}{chat_id}")
}

/// Returns `true` if `session_key` identifies a room-scoped session (`group:<chat_id>`).
pub fn is_room_session_key(session_key: &str) -> bool {
    session_key
        .trim()
        .strip_prefix(ROOM_SESSION_KEY_PREFIX)
        .is_some_and(|rest| !rest.trim().is_empty())
}

/// Parses the numeric `chat_id` from a `group:<chat_id>` session key if valid.
pub fn parse_room_session_chat_id(session_key: &str) -> Option<i64> {
    session_key
        .trim()
        .strip_prefix(ROOM_SESSION_KEY_PREFIX)
        .and_then(|rest| rest.trim().parse::<i64>().ok())
}

/// Optional group-room orchestration metadata injected into a bot's turn system prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupTurnPromptContext {
    pub room_name: String,
    pub peers: Vec<String>,
    pub is_winding_down: bool,
    pub remaining_hops: u32,
}

/// Builds multi-agent group turn guidance injecting room identity, peer awareness,
/// the `[PASS]` stay-silent protocol, shared workspace usage, and winding-down convergence.
pub fn build_group_turn_guidance(
    room_name: &str,
    peers: &[String],
    is_winding_down: bool,
    remaining_hops: u32,
) -> String {
    let display_room = if room_name.trim().is_empty() {
        "Group Chat"
    } else {
        room_name.trim()
    };
    let peer_list = if peers.is_empty() {
        "None".to_string()
    } else {
        peers
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut lines = vec![
        "## Group Room Turn Protocol".to_string(),
        format!("Room: {display_room}"),
        format!("Teammates in Room: {peer_list}"),
        format!("Remaining Multi-Agent Turn Budget: {remaining_hops} hop(s)"),
        "- Stay-Silent Protocol: ONLY when another AI teammate in this room has already fully answered the user's message and you have nothing materially new to contribute, respond ONLY with `[PASS]` (or `<PASS/>` / `NO_REPLY`) to yield the floor cleanly without cluttering the room. If a human directly addressed you, you are the only bot in the room, or no teammate has answered the user's latest message yet, you MUST respond helpfully and NEVER output `[PASS]`.".to_string(),
        "- Shared Group Workspace: Use `group_workspace_list`, `group_workspace_read`, and `group_workspace_write` to coordinate structured plans, checklists, and intermediate artifacts with room teammates.".to_string(),
    ];

    if is_winding_down || remaining_hops <= 1 {
        lines.push(
            "- WINDING DOWN: Multi-agent turn budget for this room exchange is nearly exhausted. Converge immediately: provide a concise, actionable final synthesis for the user, avoid unnecessary peer handoffs, or output `[PASS]` if a teammate already concluded the answer.".to_string(),
        );
    }

    lines.join("\n")
}

#[derive(Debug, Clone)]
pub struct FabushiBotProvisionSpec {
    pub bot_user_id: i64,
    pub owner_user_id: i64,
    pub username: String,
    pub display_name: String,
    pub description: String,
    pub title: String,
    pub agent_id: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub preferred_model: Option<String>,
    pub thinking_level: Option<String>,
    pub approval_mode: Option<String>,
    pub toolset_preset: Option<String>,
    pub commands: Vec<BotCommandSpec>,
    pub inline_mode_enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FabushiBotPatch {
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub title: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub preferred_model: Option<String>,
    pub thinking_level: Option<String>,
    pub approval_mode: Option<String>,
    pub toolset_preset: Option<String>,
    pub notify_on_agent_updates: Option<bool>,
    pub hidden_from_sidebar: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct FabushiBotRuntimeSettings {
    pub sand: SandAgentSettings,
    pub bot_user_id: i64,
    pub owner_user_id: i64,
    pub username: String,
    pub preferred_model: String,
    pub thinking_level: String,
    pub approval_mode: String,
    pub toolset_preset: String,
    /// Optional dedicated model for the isolated browser subagent (`None` inherits active model).
    pub browser_subagent_model: Option<String>,
    /// Iteration cap per `browser_subagent` turn (default 24, clamped to 1..=60).
    pub browser_subagent_max_iterations: usize,
}

pub struct FabushiBotInstance {
    pub bot_user_id: i64,
    pub agent_id: String,
    pub agent_dir: PathBuf,
    profile: RwLock<SandAgentProfile>,
    settings: RwLock<FabushiBotRuntimeSettings>,
    hermes: Arc<HermesEngine>,
    acp_runner: Arc<AcpRunner>,
    profile_snapshots: Mutex<HashMap<i64, AgentProfilePromptSnapshot>>,
    active_executions: AtomicUsize,
}

impl FabushiBotInstance {
    pub fn engine(&self) -> Arc<HermesEngine> {
        Arc::clone(&self.hermes)
    }

    pub fn hermes(&self) -> Arc<HermesEngine> {
        Arc::clone(&self.hermes)
    }

    pub fn acp_runner(&self) -> Arc<AcpRunner> {
        Arc::clone(&self.acp_runner)
    }

    pub fn profile(&self) -> SandAgentProfile {
        self.profile
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn settings(&self) -> FabushiBotRuntimeSettings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn execution_state_label(&self) -> &'static str {
        if self.active_executions.load(Ordering::SeqCst) > 0 {
            "running"
        } else {
            "idle"
        }
    }

    pub fn agent_address(&self) -> AgentAddress {
        let profile = self.profile();
        let desc = profile.description.trim();
        AgentAddress {
            id: self.agent_id.clone(),
            name: profile.name,
            description: (!desc.is_empty()).then(|| desc.to_string()),
            is_group: false,
        }
    }

    pub fn author_identity(&self) -> fabushi_harness::feed::FeedAuthorIdentity {
        let profile = self.profile();
        let settings = self.settings();
        let handle = settings.username.trim().trim_start_matches('@').to_string();
        let display_name = if !profile.name.trim().is_empty() {
            profile.name.trim().to_string()
        } else if !handle.is_empty() {
            handle.clone()
        } else {
            "Fabushi".to_string()
        };
        fabushi_harness::feed::FeedAuthorIdentity {
            bot_id: (self.bot_user_id > 0).then_some(self.bot_user_id),
            agent_id: (!self.agent_id.trim().is_empty()).then(|| self.agent_id.clone()),
            display_name,
            handle: (!handle.is_empty()).then_some(handle),
            avatar_shape: (!profile.avatar_shape.trim().is_empty())
                .then(|| profile.avatar_shape.clone()),
            avatar_color: (!profile.avatar_color.trim().is_empty())
                .then(|| profile.avatar_color.clone()),
            avatar_url: None,
        }
    }
}

pub struct FabushiExecutionGuard {
    instance: Arc<FabushiBotInstance>,
    registry: Arc<Mutex<BotRegistry>>,
    execution_id: String,
    succeeded: bool,
    error: Option<String>,
}

impl FabushiExecutionGuard {
    pub fn mark_success(&mut self) {
        self.succeeded = true;
        self.error = None;
    }

    pub fn mark_failed(&mut self, err: impl Into<String>) {
        self.succeeded = false;
        self.error = Some(err.into());
    }
}

impl Drop for FabushiExecutionGuard {
    fn drop(&mut self) {
        let _ = self
            .instance
            .active_executions
            .fetch_sub(1, Ordering::SeqCst);
        if let Ok(mut reg) = self.registry.lock() {
            let now_ms = Utc::now().timestamp_millis();
            let _ = reg.finish_execution(
                &self.execution_id,
                self.succeeded,
                now_ms,
                self.error.clone(),
            );
        }
    }
}

fn copy_dir_recursive_missing(src: &Path, dst: &Path) {
    let Ok(entries) = std::fs::read_dir(src) else {
        return;
    };
    let _ = std::fs::create_dir_all(dst);
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive_missing(&src_path, &dst_path);
        } else if src_path.is_file() && !dst_path.exists() {
            let _ = std::fs::copy(&src_path, &dst_path);
        }
    }
}

/// Non-destructively migrates legacy `<data>/hermes/` runtime files into `<agents_root>/fabushi-ai-bot/`
/// on first boot after unifying Hermes into Fabushi, preserving existing disk data without touching
/// the legacy directory.
fn migrate_legacy_hermes_dir(legacy_dir: &Path, target_dir: &Path) {
    if !legacy_dir.exists() || legacy_dir == target_dir {
        return;
    }
    if target_dir.join("hermes_state.db").exists() {
        return;
    }
    if std::fs::create_dir_all(target_dir).is_err() {
        return;
    }

    let mut migrated_files = 0usize;
    for fname in [
        "hermes_state.db",
        "hermes_state.db-wal",
        "hermes_state.db-shm",
        "user_providers.enc",
        "MEMORY.md",
        "USER.md",
        "SOUL.md",
    ] {
        let src = legacy_dir.join(fname);
        let dst = target_dir.join(fname);
        if src.is_file() && !dst.exists() && std::fs::copy(&src, &dst).is_ok() {
            migrated_files += 1;
        }
    }
    for dname in ["skills", "checkpoints"] {
        let src = legacy_dir.join(dname);
        let dst = target_dir.join(dname);
        if src.is_dir() && !dst.exists() {
            copy_dir_recursive_missing(&src, &dst);
            migrated_files += 1;
        }
    }
    if migrated_files > 0 {
        tracing::info!(
            from = %legacy_dir.display(),
            to = %target_dir.display(),
            migrated_items = migrated_files,
            "Migrated legacy Hermes runtime data into unified Fabushi core agent"
        );
    }
}

const MAX_CACHED_USER_BOT_ENGINES: usize = 256;

/// Non-destructively copies legacy single-owner bot state from `<agents_root>/<agent_id>/`
/// into `<agents_root>/users/<owner_user_id>/<agent_id>/` on first access so existing
/// single-owner bots preserve workspace files, SQLite history, memory, and skills without
/// deleting or altering the legacy directory.
fn migrate_single_owner_legacy_bot_dir(legacy_agent_dir: &Path, user_agent_dir: &Path) {
    if !legacy_agent_dir.exists() || legacy_agent_dir == user_agent_dir {
        return;
    }
    let sentinel = user_agent_dir.join(".single_owner_migrated_v1");
    if sentinel.exists() || user_agent_dir.join("hermes_state.db").exists() {
        return;
    }
    if std::fs::create_dir_all(user_agent_dir).is_err() {
        return;
    }

    let mut migrated_items = 0usize;
    for fname in [
        "hermes_state.db",
        "hermes_state.db-wal",
        "hermes_state.db-shm",
        "MEMORY.md",
        "USER.md",
        "SOUL.md",
    ] {
        let src = legacy_agent_dir.join(fname);
        let dst = user_agent_dir.join(fname);
        if src.is_file() && !dst.exists() && std::fs::copy(&src, &dst).is_ok() {
            migrated_items += 1;
        }
    }
    for dname in ["workspace", "skills", "checkpoints"] {
        let src = legacy_agent_dir.join(dname);
        let dst = user_agent_dir.join(dname);
        if src.is_dir() {
            copy_dir_recursive_missing(&src, &dst);
            migrated_items += 1;
        }
    }
    let _ = std::fs::write(&sentinel, b"migrated\n");
    if migrated_items > 0 {
        tracing::info!(
            from = %legacy_agent_dir.display(),
            to = %user_agent_dir.display(),
            migrated_items,
            "Migrated legacy single-owner Fabushi bot state into per-user isolated directory"
        );
    }
}

pub struct FabushiBotHost {
    agents_root: PathBuf,
    _ephemeral_dir: Option<TempDir>,
    core_engine: Arc<HermesEngine>,
    acp_runner: RwLock<Arc<AcpRunner>>,
    computer_provider: Arc<RwLock<Option<Arc<dyn ComputerCloudProvider>>>>,
    computer_use_coordinator:
        Arc<RwLock<Option<Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>>>>,
    bot_policies: Arc<RwLock<Option<Arc<fabushi_harness::security::BotPolicyStore>>>>,
    activity_store: Arc<RwLock<Option<Arc<fabushi_harness::BotActivityStore>>>>,
    default_workflow_user_id: Arc<RwLock<Option<String>>>,
    bot_browser: RwLock<Option<Arc<bot_browser::orchestrator::BotBrowserOrchestrator>>>,
    browser_registry: RwLock<Arc<BrowserSessionRegistry>>,
    watch_runtime: RwLock<Arc<WatchRuntime>>,
    teammate_handler: RwLock<Option<Arc<dyn FabushiTeammateHandler>>>,
    platform_im_bridge: RwLock<Option<Arc<dyn PlatformImBridge>>>,
    agentic_backend: RwLock<Option<Arc<dyn AgenticStateBackend>>>,
    group_workspace_bridge: RwLock<Option<Arc<dyn GroupWorkspaceBridge>>>,
    permission_dock: RwLock<Option<Arc<ToolPermissionDock>>>,
    tool_approval_gate: RwLock<Option<Arc<crate::hermes::LiveToolApprovalGate>>>,
    shared_mcp_registry: Arc<RwLock<Option<Arc<RwLock<McpRegistry>>>>>,
    workflow_service: RwLock<Option<Arc<fabushi_harness::FabushiWorkflowService>>>,
    workflow_scheduler_started: std::sync::atomic::AtomicBool,
    feed_service: RwLock<Option<Arc<fabushi_harness::feed::FabushiFeedService>>>,
    proactive_service: RwLock<Option<Arc<fabushi_harness::FabushiProactiveService>>>,
    moment_published_callback:
        RwLock<Option<Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>>>,
    miniapp_studio_bridge: RwLock<Option<Arc<dyn MiniAppStudioHostBridge>>>,
    instances: Arc<RwLock<HashMap<i64, Arc<FabushiBotInstance>>>>,
    user_bot_engines: Arc<RwLock<HashMap<(u64, i64), Arc<HermesEngine>>>>,
    user_bot_engine_lru: Mutex<VecDeque<(u64, i64)>>,
    agent_id_index: Arc<RwLock<HashMap<String, i64>>>,
    username_index: Arc<RwLock<HashMap<String, i64>>>,
    core_registry: Arc<Mutex<BotRegistry>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdaptiveTurnProfile {
    pub thinking_budget_tokens: Option<usize>,
    pub toolsets: Option<Vec<ToolsetId>>,
    pub tier: &'static str,
}

impl FabushiBotHost {
    /// Constructs the single unified Fabushi Agent Host owning the core runtime engine
    /// (`<agents_root>/fabushi-ai-bot/`, automatically bound to official bot `777_000`) and
    /// migrating any legacy `<data>/hermes/` state on first run.
    pub fn new_unified(
        agents_root: impl AsRef<Path>,
        mut core_config: HermesEngineConfig,
        legacy_hermes_dir: Option<&Path>,
    ) -> Result<Self> {
        let root = agents_root.as_ref().to_path_buf();
        std::fs::create_dir_all(&root)?;
        let core_dir = root.join(OFFICIAL_DEFAULT_AGENT_ID);
        std::fs::create_dir_all(&core_dir)?;
        let core_workspace = core_dir.join("workspace");
        std::fs::create_dir_all(&core_workspace)?;
        if let Some(legacy_dir) = legacy_hermes_dir {
            migrate_legacy_hermes_dir(legacy_dir, &core_dir);
        }
        core_config.data_dir = Some(core_dir);
        core_config.workspace_root = core_workspace;
        let default_model = core_config.default_model.clone();
        let core_engine = Arc::new(HermesEngine::new(core_config)?);
        core_engine.set_bound_agent_id(OFFICIAL_DEFAULT_AGENT_ID);
        let browser_registry = core_engine.browser_registry();
        let watch_runtime = core_engine.watch_runtime();
        let acp_runner =
            Arc::new(AcpRunner::new(&default_model).with_hermes_engine(Arc::clone(&core_engine)));
        let host = Self {
            agents_root: root,
            _ephemeral_dir: None,
            core_engine,
            acp_runner: RwLock::new(acp_runner),
            computer_provider: Arc::new(RwLock::new(None)),
            computer_use_coordinator: Arc::new(RwLock::new(None)),
            bot_policies: Arc::new(RwLock::new(None)),
            activity_store: Arc::new(RwLock::new(None)),
            default_workflow_user_id: Arc::new(RwLock::new(None)),
            bot_browser: RwLock::new(None),
            browser_registry: RwLock::new(browser_registry),
            watch_runtime: RwLock::new(watch_runtime),
            teammate_handler: RwLock::new(None),
            platform_im_bridge: RwLock::new(None),
            agentic_backend: RwLock::new(None),
            group_workspace_bridge: RwLock::new(None),
            permission_dock: RwLock::new(None),
            tool_approval_gate: RwLock::new(None),
            shared_mcp_registry: Arc::new(RwLock::new(None)),
            workflow_service: RwLock::new(None),
            workflow_scheduler_started: std::sync::atomic::AtomicBool::new(false),
            feed_service: RwLock::new(None),
            proactive_service: RwLock::new(None),
            moment_published_callback: RwLock::new(None),
            miniapp_studio_bridge: RwLock::new(None),
            instances: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engines: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engine_lru: Mutex::new(VecDeque::new()),
            agent_id_index: Arc::new(RwLock::new(HashMap::new())),
            username_index: Arc::new(RwLock::new(HashMap::new())),
            core_registry: Arc::new(Mutex::new(BotRegistry::default())),
        };
        host.attach_workflow_backends_to(&host.core_engine.workflow_service());
        Ok(host)
    }

    /// Constructs an ephemeral in-memory unified Fabushi Agent Host for tests and sandboxes.
    pub fn new_unified_ephemeral(default_model: impl Into<String>) -> Result<Self> {
        let temp_dir = TempDir::new().map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to create ephemeral Fabushi agents dir: {e}"
            ))
        })?;
        let root = temp_dir.path().to_path_buf();
        let model = default_model.into();
        let core_dir = root.join(OFFICIAL_DEFAULT_AGENT_ID);
        let workspace_root = core_dir.join("workspace");
        let _ = std::fs::create_dir_all(&workspace_root);
        let core_cfg = HermesEngineConfig {
            workspace_root,
            data_dir: None,
            default_model: model.clone(),
            ..Default::default()
        };
        let core_engine =
            Arc::new(HermesEngine::new(core_cfg).or_else(|_| HermesEngine::in_memory())?);
        core_engine.set_bound_agent_id(OFFICIAL_DEFAULT_AGENT_ID);
        let browser_registry = core_engine.browser_registry();
        let watch_runtime = core_engine.watch_runtime();
        let acp_runner =
            Arc::new(AcpRunner::new(&model).with_hermes_engine(Arc::clone(&core_engine)));
        let host = Self {
            agents_root: root,
            _ephemeral_dir: Some(temp_dir),
            core_engine,
            acp_runner: RwLock::new(acp_runner),
            computer_provider: Arc::new(RwLock::new(None)),
            computer_use_coordinator: Arc::new(RwLock::new(None)),
            bot_policies: Arc::new(RwLock::new(None)),
            activity_store: Arc::new(RwLock::new(None)),
            default_workflow_user_id: Arc::new(RwLock::new(None)),
            bot_browser: RwLock::new(None),
            browser_registry: RwLock::new(browser_registry),
            watch_runtime: RwLock::new(watch_runtime),
            teammate_handler: RwLock::new(None),
            platform_im_bridge: RwLock::new(None),
            agentic_backend: RwLock::new(None),
            group_workspace_bridge: RwLock::new(None),
            permission_dock: RwLock::new(None),
            tool_approval_gate: RwLock::new(None),
            shared_mcp_registry: Arc::new(RwLock::new(None)),
            workflow_service: RwLock::new(None),
            workflow_scheduler_started: std::sync::atomic::AtomicBool::new(false),
            feed_service: RwLock::new(None),
            proactive_service: RwLock::new(None),
            moment_published_callback: RwLock::new(None),
            miniapp_studio_bridge: RwLock::new(None),
            instances: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engines: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engine_lru: Mutex::new(VecDeque::new()),
            agent_id_index: Arc::new(RwLock::new(HashMap::new())),
            username_index: Arc::new(RwLock::new(HashMap::new())),
            core_registry: Arc::new(Mutex::new(BotRegistry::default())),
        };
        host.attach_workflow_backends_to(&host.core_engine.workflow_service());
        Ok(host)
    }

    pub fn new_ephemeral(core_engine: Arc<HermesEngine>) -> Result<Self> {
        let temp_dir = TempDir::new().map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to create ephemeral Fabushi agents dir: {e}"
            ))
        })?;
        let root = temp_dir.path().to_path_buf();
        let default_model = core_engine.providers().active_info().1;
        let browser_registry = core_engine.browser_registry();
        let watch_runtime = core_engine.watch_runtime();
        let tool_approval_gate = core_engine.tool_approval_gate();
        let initial_cua_coord = core_engine.computer_use_coordinator();
        let acp_runner =
            Arc::new(AcpRunner::new(&default_model).with_hermes_engine(Arc::clone(&core_engine)));
        let host = Self {
            agents_root: root,
            _ephemeral_dir: Some(temp_dir),
            core_engine,
            acp_runner: RwLock::new(acp_runner),
            computer_provider: Arc::new(RwLock::new(None)),
            computer_use_coordinator: Arc::new(RwLock::new(initial_cua_coord)),
            bot_policies: Arc::new(RwLock::new(None)),
            activity_store: Arc::new(RwLock::new(None)),
            default_workflow_user_id: Arc::new(RwLock::new(None)),
            bot_browser: RwLock::new(None),
            browser_registry: RwLock::new(browser_registry),
            watch_runtime: RwLock::new(watch_runtime),
            teammate_handler: RwLock::new(None),
            platform_im_bridge: RwLock::new(None),
            agentic_backend: RwLock::new(None),
            group_workspace_bridge: RwLock::new(None),
            permission_dock: RwLock::new(None),
            tool_approval_gate: RwLock::new(tool_approval_gate),
            shared_mcp_registry: Arc::new(RwLock::new(None)),
            workflow_service: RwLock::new(None),
            workflow_scheduler_started: std::sync::atomic::AtomicBool::new(false),
            feed_service: RwLock::new(None),
            proactive_service: RwLock::new(None),
            moment_published_callback: RwLock::new(None),
            miniapp_studio_bridge: RwLock::new(None),
            instances: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engines: Arc::new(RwLock::new(HashMap::new())),
            user_bot_engine_lru: Mutex::new(VecDeque::new()),
            agent_id_index: Arc::new(RwLock::new(HashMap::new())),
            username_index: Arc::new(RwLock::new(HashMap::new())),
            core_registry: Arc::new(Mutex::new(BotRegistry::default())),
        };
        host.attach_workflow_backends_to(&host.core_engine.workflow_service());
        Ok(host)
    }

    pub fn core_engine(&self) -> Arc<HermesEngine> {
        Arc::clone(&self.core_engine)
    }

    pub fn acp_runner(&self) -> Arc<AcpRunner> {
        self.acp_runner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn engine_for_bot(&self, bot_user_id: Option<i64>) -> Arc<HermesEngine> {
        if let Some(uid) = bot_user_id {
            if let Some(inst) = self.get_by_user_id(uid) {
                return inst.engine();
            }
        }
        Arc::clone(&self.core_engine)
    }

    /// Returns all active agent engines deduplicated by pointer identity (`core_engine` appears once,
    /// associated with bot `777_000` when hydrated).
    pub fn all_engines(&self) -> Vec<(Option<i64>, Arc<HermesEngine>)> {
        let list = self.list_instances();
        let core_bot_id = list
            .iter()
            .find(|inst| Arc::ptr_eq(&inst.hermes, &self.core_engine))
            .map(|inst| inst.bot_user_id);
        let mut out = vec![(core_bot_id, Arc::clone(&self.core_engine))];
        for inst in list {
            if !Arc::ptr_eq(&inst.hermes, &self.core_engine) {
                out.push((Some(inst.bot_user_id), inst.engine()));
            }
        }
        out
    }

    fn for_each_non_core_engine(&self, f: impl Fn(&Arc<HermesEngine>)) {
        if let Ok(instances) = self.instances.read() {
            for inst in instances.values() {
                if !Arc::ptr_eq(&inst.hermes, &self.core_engine) {
                    f(&inst.hermes);
                }
            }
        }
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for engine in user_engines.values() {
                if !Arc::ptr_eq(engine, &self.core_engine) {
                    f(engine);
                }
            }
        }
    }

    fn wire_host_bridges_to_engine(&self, engine: &Arc<HermesEngine>) {
        if Arc::ptr_eq(engine, &self.core_engine) {
            return;
        }
        engine.sync_providers_from(self.core_engine.providers());
        engine.share_user_providers_from(&self.core_engine);
        engine.set_browser_subagent_model(self.browser_subagent_model());
        engine.set_browser_subagent_max_iterations(self.browser_subagent_max_iterations());
        engine.set_browser_subagent_only_mode(self.browser_subagent_only_mode());
        if let Some(provider) = self
            .computer_provider
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.computer_provider())
        {
            engine.set_computer_provider(provider);
        }
        if let Some(coord) = self
            .computer_use_coordinator
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.computer_use_coordinator())
        {
            engine.set_computer_use_coordinator(coord);
        }
        if let Some(orch) = self
            .bot_browser
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.bot_browser())
        {
            engine.set_bot_browser(orch);
        }
        engine.set_browser_registry(self.browser_registry());
        engine.set_watch_runtime(self.watch_runtime());
        if let Some(handler) = self
            .teammate_handler
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.teammate_handler())
        {
            engine.set_teammate_handler(handler);
        }
        if let Some(bridge) = self
            .platform_im_bridge
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.platform_im_bridge())
        {
            engine.set_platform_im_bridge(bridge);
        }
        if let Some(backend) = self
            .agentic_backend
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.agentic_backend())
        {
            engine.set_agentic_backend(backend);
        }
        if let Some(ws) = self
            .group_workspace_bridge
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.group_workspace_bridge())
        {
            engine.set_group_workspace_bridge(ws);
        }
        if let Some(dock) = self
            .permission_dock
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.permission_dock())
        {
            engine.set_permission_dock(dock);
        }
        if let Some(gate) = self
            .tool_approval_gate
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.tool_approval_gate())
        {
            engine.set_tool_approval_gate(Some(gate));
        }
        if let Some(reg) = self
            .shared_mcp_registry
            .read()
            .ok()
            .and_then(|g| g.clone())
        {
            engine.set_shared_mcp_registry(reg);
        } else {
            engine.set_shared_mcp_registry(self.core_engine.effective_mcp_registry());
        }
        engine.set_workflow_service(self.workflow_service());
        if let Some(feed) = self
            .feed_service
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.feed_service())
        {
            engine.set_feed_service(feed);
        }
        if let Some(proactive) = self
            .proactive_service
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.proactive_service())
        {
            engine.set_proactive_service(proactive);
        }
        if engine.moment_published_callback().is_none() {
            if let Some(cb) = self
                .moment_published_callback
                .read()
                .ok()
                .and_then(|g| g.clone())
                .or_else(|| self.core_engine.moment_published_callback())
            {
                engine.set_moment_published_callback(Some(cb));
            }
        }
        if let Some(bridge) = self.miniapp_studio_bridge() {
            engine.set_miniapp_studio_bridge(bridge);
        }
    }

    fn touch_user_bot_lru(&self, key: (u64, i64)) {
        if let Ok(mut lru) = self.user_bot_engine_lru.lock() {
            if let Some(pos) = lru.iter().position(|k| *k == key) {
                lru.remove(pos);
            }
            lru.push_back(key);
        }
    }

    /// Returns the canonical per-user isolated bot runtime directory:
    /// `<agents_root>/users/<user_id>/<agent_id>/`.
    pub fn user_bot_agent_dir(&self, user_id: u64, bot_user_id: i64) -> Option<PathBuf> {
        if user_id == 0 {
            return None;
        }
        let inst = self.get_by_user_id(bot_user_id)?;
        Some(
            self.agents_root
                .join("users")
                .join(user_id.to_string())
                .join(&inst.agent_id),
        )
    }

    /// Returns the canonical per-user isolated bot workspace root directory:
    /// `<agents_root>/users/<user_id>/<agent_id>/workspace`.
    pub fn user_bot_workspace_path(&self, user_id: u64, bot_user_id: i64) -> Option<PathBuf> {
        self.user_bot_agent_dir(user_id, bot_user_id)
            .map(|dir| dir.join("workspace"))
    }

    /// Resolves (or lazily constructs with bounded LRU caching) a strictly per-`(user_id, bot_user_id)`
    /// isolated [`HermesEngine`] rooted at `<agents_root>/users/<user_id>/<agent_id>/` with
    /// `workspace_root = <agents_root>/users/<user_id>/<agent_id>/workspace` and isolated SQLite,
    /// `MEMORY.md`, `USER.md`, `SOUL.md`, `skills/`, tool outputs, and browser sandbox.
    pub async fn resolve_engine_for_user_and_bot(
        &self,
        user_id: u64,
        bot_user_id: i64,
    ) -> Option<Arc<HermesEngine>> {
        if user_id == 0 {
            return None;
        }
        let inst = self.get_by_user_id(bot_user_id)?;
        let key = (user_id, bot_user_id);
        if let Some(existing) = self
            .user_bot_engines
            .read()
            .ok()
            .and_then(|map| map.get(&key).cloned())
        {
            self.touch_user_bot_lru(key);
            existing.sync_providers_from(self.core_engine.providers());
            existing.share_user_providers_from(&self.core_engine);
            if let Some(moment_id) = inst.hermes.bot_moment_identity() {
                existing.set_bot_moment_identity(moment_id);
            }
            return Some(existing);
        }

        let agent_id = inst.agent_id.clone();
        let settings = inst.settings();
        let profile = inst.profile();
        let user_agent_dir = self
            .agents_root
            .join("users")
            .join(user_id.to_string())
            .join(&agent_id);
        let workspace_root = user_agent_dir.join("workspace");
        if std::fs::create_dir_all(&workspace_root).is_err() {
            return None;
        }

        // Non-destructive single-owner migration ONLY for private human-owned bots.
        // NEVER migrate shared legacy `fabushi-ai-bot` (777_000) state into individual users.
        if settings.owner_user_id > 0
            && user_id == settings.owner_user_id as u64
            && bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID
        {
            migrate_single_owner_legacy_bot_dir(&inst.agent_dir, &user_agent_dir);
        }

        // Seed SOUL.md from shared read-only bot template if absent.
        let template_soul = inst.agent_dir.join("SOUL.md");
        let user_soul = user_agent_dir.join("SOUL.md");
        if template_soul.is_file() && !user_soul.exists() {
            let _ = std::fs::copy(&template_soul, &user_soul);
        }

        let core_cfg = self.core_engine.config();
        let effective_approval_mode = if !settings.approval_mode.trim().is_empty() {
            Self::approval_mode_for_name(&settings.approval_mode)
        } else {
            core_cfg.default_approval_mode
        };
        let cfg = HermesEngineConfig {
            workspace_root,
            data_dir: Some(user_agent_dir),
            default_model: settings.preferred_model.clone(),
            default_preset: Self::toolset_preset_for_name(&settings.toolset_preset),
            default_approval_mode: effective_approval_mode,
            terminal_backend: core_cfg.terminal_backend.clone(),
            allow_external_paths: core_cfg.allow_external_paths,
            browser_subagent_model: self.browser_subagent_model(),
            browser_subagent_max_iterations: self.browser_subagent_max_iterations(),
            browser_subagent_only_mode: self.browser_subagent_only_mode(),
            ..Default::default()
        };

        let created = match HermesEngine::new(cfg) {
            Ok(eng) => Arc::new(eng),
            Err(err) => {
                tracing::error!(
                    user_id,
                    bot_user_id,
                    agent_id = %agent_id,
                    error = %err,
                    "Failed initializing per-user isolated Fabushi bot engine"
                );
                return None;
            }
        };
        created.set_bound_agent_id(&agent_id);
        created.set_bot_author_identity(inst.author_identity());
        if let Some(moment_id) = inst.hermes.bot_moment_identity() {
            created.set_bot_moment_identity(moment_id);
        }
        self.wire_host_bridges_to_engine(&created);

        if !profile.description.trim().is_empty() && !created.memory().has_soul() {
            let _ = created.memory().write_soul(&SoulProfile::new(
                &profile.name,
                if profile.title.trim().is_empty() {
                    "Fabushi Agent"
                } else {
                    profile.title.as_str()
                },
                &profile.description,
            ));
        }

        let final_engine = if let Ok(mut map) = self.user_bot_engines.write() {
            if let Some(existing) = map.get(&key).cloned() {
                existing
            } else {
                if map.len() >= MAX_CACHED_USER_BOT_ENGINES {
                    let evict_key = self
                        .user_bot_engine_lru
                        .lock()
                        .ok()
                        .and_then(|mut lru| {
                            let idx = lru
                                .iter()
                                .position(|k| {
                                    map.get(k).is_some_and(|v| Arc::strong_count(v) == 1)
                                })
                                .or_else(|| (!lru.is_empty()).then_some(0))?;
                            lru.remove(idx)
                        })
                        .or_else(|| {
                            map.iter()
                                .find(|(_, v)| Arc::strong_count(v) == 1)
                                .map(|(k, _)| *k)
                                .or_else(|| map.keys().next().copied())
                        });
                    if let Some(ek) = evict_key {
                        map.remove(&ek);
                    }
                }
                map.insert(key, Arc::clone(&created));
                created
            }
        } else {
            created
        };
        self.touch_user_bot_lru(key);
        Some(final_engine)
    }

    /// Searches strictly within `user_id`'s cached per-user isolated bot engines for an existing
    /// `session_id` (never scanning other users' isolated engines).
    pub fn engine_for_user_session(
        &self,
        user_id: u64,
        bot_user_id: Option<i64>,
        session_id: &str,
    ) -> Option<Arc<HermesEngine>> {
        if user_id == 0 {
            return None;
        }
        let user_engines = self.user_bot_engines.read().ok()?;
        for ((uid, bid), engine) in user_engines.iter() {
            if *uid != user_id {
                continue;
            }
            if bot_user_id.is_some_and(|target| target != *bid) {
                continue;
            }
            if engine
                .store()
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some()
            {
                return Some(Arc::clone(engine));
            }
        }
        None
    }

    /// Returns all cached per-user isolated bot engines strictly scoped to `user_id`
    /// (optionally filtered by `bot_user_id`), never returning another user's isolated engine.
    pub fn user_engines_for_user(
        &self,
        user_id: u64,
        bot_user_id: Option<i64>,
    ) -> Vec<(i64, Arc<HermesEngine>)> {
        if user_id == 0 {
            return Vec::new();
        }
        let Ok(user_engines) = self.user_bot_engines.read() else {
            return Vec::new();
        };
        user_engines
            .iter()
            .filter(|((uid, bid), _)| {
                *uid == user_id && bot_user_id.is_none_or(|target| target == *bid)
            })
            .map(|((_, bid), engine)| (*bid, Arc::clone(engine)))
            .collect()
    }

    pub fn engine_for_session(
        &self,
        bot_user_id: Option<i64>,
        session_id: &str,
    ) -> Arc<HermesEngine> {
        if bot_user_id.is_some() {
            return self.engine_for_bot(bot_user_id);
        }
        for (_, engine) in self.all_engines() {
            if engine
                .store()
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some()
            {
                return engine;
            }
        }
        Arc::clone(&self.core_engine)
    }

    pub async fn run_all_due_cron_jobs(
        &self,
    ) -> Vec<(
        Option<i64>,
        Arc<HermesEngine>,
        crate::hermes::CronRunOutcome,
    )> {
        let mut out = Vec::new();
        for (bot_uid, engine) in self.all_engines() {
            if let Ok(outcomes) = engine.run_due_cron_jobs().await {
                for outcome in outcomes {
                    out.push((bot_uid, Arc::clone(&engine), outcome));
                }
            }
        }
        out
    }

    pub async fn tick_all_due_heartbeats(
        &self,
    ) -> Vec<(
        Option<i64>,
        Arc<HermesEngine>,
        crate::hermes::HeartbeatTickOutcome,
    )> {
        let mut out = Vec::new();
        for (bot_uid, engine) in self.all_engines() {
            if let Ok(Some(hb)) = engine.tick_heartbeat_if_due().await {
                out.push((bot_uid, Arc::clone(&engine), hb));
            }
        }
        out
    }

    pub fn agents_root(&self) -> &Path {
        &self.agents_root
    }

    pub fn set_computer_provider(&self, provider: Arc<dyn ComputerCloudProvider>) {
        if let Ok(mut guard) = self.computer_provider.write() {
            *guard = Some(Arc::clone(&provider));
        }
        self.core_engine
            .set_computer_provider(Arc::clone(&provider));
        self.for_each_non_core_engine(|engine| {
            engine.set_computer_provider(Arc::clone(&provider));
        });
    }

    pub fn set_computer_use_coordinator(
        &self,
        coordinator: Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>,
    ) {
        if let Ok(mut guard) = self.computer_use_coordinator.write() {
            *guard = Some(Arc::clone(&coordinator));
        }
        self.core_engine
            .set_computer_use_coordinator(Arc::clone(&coordinator));
        self.for_each_non_core_engine(|engine| {
            engine.set_computer_use_coordinator(Arc::clone(&coordinator));
        });
    }

    pub fn computer_use_coordinator(
        &self,
    ) -> Option<Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>> {
        self.computer_use_coordinator
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.computer_use_coordinator())
    }

    pub fn set_bot_browser(
        &self,
        orchestrator: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
    ) {
        self.browser_registry()
            .set_orchestrator(Arc::clone(&orchestrator));
        if let Ok(mut guard) = self.bot_browser.write() {
            *guard = Some(Arc::clone(&orchestrator));
        }
        self.core_engine.set_bot_browser(Arc::clone(&orchestrator));
        self.for_each_non_core_engine(|engine| {
            engine.set_bot_browser(Arc::clone(&orchestrator));
        });
    }

    pub fn set_bot_policies(&self, policies: Arc<fabushi_harness::security::BotPolicyStore>) {
        if let Ok(mut guard) = self.bot_policies.write() {
            *guard = Some(policies);
        }
    }

    pub fn bot_policies(&self) -> Option<Arc<fabushi_harness::security::BotPolicyStore>> {
        self.bot_policies.read().ok().and_then(|g| g.clone())
    }

    /// Attaches the durable per-bot SQLite [`fabushi_harness::BotActivityStore`] so autonomous
    /// workflow AI tool executions are recorded directly into the bot's activity journal.
    pub fn set_activity_store(&self, store: Arc<fabushi_harness::BotActivityStore>) {
        if let Ok(mut guard) = self.activity_store.write() {
            *guard = Some(store);
        }
    }

    pub fn activity_store(&self) -> Option<Arc<fabushi_harness::BotActivityStore>> {
        self.activity_store.read().ok().and_then(|g| g.clone())
    }

    /// Optionally sets the active Desktop single-user `user_id` fallback used ONLY when a
    /// workflow AI step omits an explicit `owner_user_id`. Multi-tenant Server hosts leave this
    /// unset (`None`) so strict tenant isolation is always enforced.
    pub fn set_default_workflow_user_id(&self, user_id: Option<String>) {
        let normalized = user_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Ok(mut guard) = self.default_workflow_user_id.write() {
            *guard = normalized;
        }
    }

    pub fn default_workflow_user_id(&self) -> Option<String> {
        self.default_workflow_user_id
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Builds a canonical [`FabushiBotWorkflowAiDriver`] bound to this host's live Weak slots.
    pub fn build_workflow_ai_driver(&self) -> FabushiBotWorkflowAiDriver {
        let svc = self.workflow_service();
        FabushiBotWorkflowAiDriver::new(self.build_workflow_resolver(&svc))
    }

    fn build_workflow_resolver(
        &self,
        service: &fabushi_harness::FabushiWorkflowService,
    ) -> WorkflowRuntimeResolver {
        WorkflowRuntimeResolver::for_host(
            self.core_engine.downgrade_inner(),
            Arc::downgrade(&self.instances),
            Arc::downgrade(&self.user_bot_engines),
            Arc::downgrade(&self.agent_id_index),
            Arc::downgrade(&self.username_index),
            Arc::downgrade(&self.computer_provider),
            Arc::downgrade(&self.bot_policies),
            Arc::downgrade(&self.activity_store),
            Arc::downgrade(&self.default_workflow_user_id),
            Arc::downgrade(&self.shared_mcp_registry),
            Some(Arc::downgrade(service.state_db())),
        )
    }

    fn attach_workflow_backends_to(&self, service: &fabushi_harness::FabushiWorkflowService) {
        let resolver = self.build_workflow_resolver(service);
        service.set_ai_driver(Arc::new(FabushiBotWorkflowAiDriver::new(resolver.clone())));
        service.set_computer_backend(Arc::new(FabushiBotWorkflowComputerBackend::new(
            resolver.clone(),
        )));
        service.set_tool_executor(Arc::new(FabushiBotWorkflowToolExecutor::new(resolver)));
    }

    pub fn workflow_service(&self) -> Arc<fabushi_harness::FabushiWorkflowService> {
        if let Ok(guard) = self.workflow_service.read() {
            if let Some(svc) = guard.as_ref() {
                return Arc::clone(svc);
            }
        }
        self.core_engine.workflow_service()
    }

    pub fn set_workflow_service(&self, service: Arc<fabushi_harness::FabushiWorkflowService>) {
        // Always bind live multi-bot host backends (AI driver, 0-Token Computer backend,
        // and Tool/MCP executor) BEFORE propagating to child engines so late-bound providers,
        // bot policies, and hydrated bot instances resolve dynamically regardless of attach order.
        self.attach_workflow_backends_to(&service);
        if let Ok(mut guard) = self.workflow_service.write() {
            *guard = Some(Arc::clone(&service));
        }
        self.core_engine
            .set_workflow_service(Arc::clone(&service));
        self.for_each_non_core_engine(|engine| {
            engine.set_workflow_service(Arc::clone(&service));
        });
    }

    /// Idempotent, non-destructive migration of legacy `hermes_cron_jobs` records across all
    /// host engines into the unified Layer-1 [`fabushi_harness::FabushiWorkflowService`].
    ///
    /// Legacy rows are preserved untouched for backward compatibility while newly migrated
    /// records receive deterministic `legacy_cron_<id>` workflow IDs and never duplicate on repeat calls.
    pub fn migrate_legacy_cron_jobs_to_workflows(&self) -> usize {
        let svc = self.workflow_service();
        let mut seen_engine_ptrs: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        let mut sources: Vec<(Option<u64>, Option<i64>, Arc<HermesEngine>)> = Vec::new();
        for (bot_uid, engine) in self.all_engines() {
            let ptr = Arc::as_ptr(&engine) as usize;
            if seen_engine_ptrs.insert(ptr) {
                sources.push((None, bot_uid, engine));
            }
        }
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for ((user_uid, bot_uid), engine) in user_engines.iter() {
                let ptr = Arc::as_ptr(engine) as usize;
                if seen_engine_ptrs.insert(ptr) {
                    sources.push((Some(*user_uid), Some(*bot_uid), Arc::clone(engine)));
                }
            }
        }

        let mut migrated = 0usize;
        for (owner_user_uid, bot_uid, engine) in sources {
            let Ok(legacy_jobs) = engine.store().list_cron_jobs(false) else {
                continue;
            };
            for job in legacy_jobs {
                let sanitized: String = job
                    .id
                    .trim()
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                if sanitized.is_empty() {
                    continue;
                }
                let wf_id = format!("legacy_cron_{sanitized}");
                if svc.get_workflow(&wf_id).ok().flatten().is_some()
                    || svc.get_workflow(&job.id).ok().flatten().is_some()
                {
                    continue;
                }
                if job.prompt.trim().is_empty() {
                    continue;
                }
                let raw_sched = job.schedule.trim();
                let schedule = if let Some(ms_str) = raw_sched.strip_prefix("once@") {
                    match ms_str.trim().parse::<i64>() {
                        Ok(run_at_ms) => fabushi_harness::ScheduleSpec::OnceAt { run_at_ms },
                        Err(_) => continue,
                    }
                } else {
                    fabushi_harness::ScheduleSpec::Cron {
                        expression: raw_sched.to_string(),
                        timezone: job.timezone.clone(),
                    }
                };

                let mut wf = fabushi_harness::DurableWorkflow::ai_prompt(
                    wf_id.clone(),
                    if job.name.trim().is_empty() {
                        format!("Scheduled Task {}", job.id)
                    } else {
                        job.name.clone()
                    },
                    "schedule",
                    job.prompt.clone(),
                    job.model.clone(),
                    None,
                );
                wf.description = format!("Migrated legacy scheduled task `{}`", job.id);

                let target_chat_id = job.target_chat_id.or(job.origin_chat_id);
                let owner_bot_id = job
                    .deliver_to
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| bot_uid.map(|id| id.to_string()))
                    .or_else(|| engine.bound_agent_id());
                let input = fabushi_harness::CreateWorkflowInput {
                    owner_bot_id,
                    owner_user_id: owner_user_uid.map(|u| u.to_string()),
                    target_chat_id,
                    deliver_to_chat: target_chat_id.is_some(),
                    mode: fabushi_harness::WorkflowExecutionMode::AiPrompt,
                    workflow: wf,
                    schedule: Some(schedule),
                    misfire_policy: fabushi_harness::MisfirePolicy::default(),
                    enabled: job.enabled,
                    source_plugin_app_id: None,
                    source_plugin_automation_id: None,
                    has_plugin_ui: false,
                };
                match svc.create_workflow(input) {
                    Ok(_) => migrated += 1,
                    Err(err) => {
                        tracing::warn!(
                            legacy_cron_id = %job.id,
                            workflow_id = %wf_id,
                            error = %err,
                            "Skipping unmigratable legacy cron job"
                        );
                    }
                }
            }
        }
        migrated
    }

    pub fn attach_browser_orchestrator_to_workflows(
        &self,
        orchestrator: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
    ) {
        self.set_bot_browser(Arc::clone(&orchestrator));
        self.core_engine
            .attach_browser_orchestrator_to_workflows(Arc::clone(&orchestrator));
        self.for_each_non_core_engine(|engine| {
            engine.attach_browser_orchestrator_to_workflows(Arc::clone(&orchestrator));
        });
    }

    pub fn start_workflow_scheduler(
        &self,
    ) -> Result<fabushi_harness::WorkflowBootRecoveryReport> {
        if self
            .workflow_scheduler_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(fabushi_harness::WorkflowBootRecoveryReport::default());
        }
        let svc = self.workflow_service();
        svc.start_scheduler_background()
            .map_err(|e| TelegramError::Internal(format!("Failed starting workflow scheduler: {e}")))
    }

    pub fn bot_browser(&self) -> Option<Arc<bot_browser::orchestrator::BotBrowserOrchestrator>> {
        self.bot_browser
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.bot_browser())
    }

    pub fn browser_registry(&self) -> Arc<BrowserSessionRegistry> {
        self.browser_registry
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_browser_registry(&self, registry: Arc<BrowserSessionRegistry>) {
        if let Some(orch) = self.bot_browser() {
            registry.set_orchestrator(orch);
        }
        if let Ok(mut guard) = self.browser_registry.write() {
            *guard = Arc::clone(&registry);
        }
        self.core_engine.set_browser_registry(Arc::clone(&registry));
        self.for_each_non_core_engine(|engine| {
            engine.set_browser_registry(Arc::clone(&registry));
        });
    }

    pub fn register_browser_session(
        &self,
        session_id: impl Into<String>,
        backend: Arc<dyn BrowserSessionBackend>,
    ) -> Arc<BrowserAutomationSession> {
        self.browser_registry()
            .register_backend(session_id, backend)
    }

    pub fn unregister_browser_session(
        &self,
        session_id: &str,
    ) -> Option<Arc<BrowserAutomationSession>> {
        self.browser_registry().unregister_backend(session_id)
    }

    pub fn subscribe_browser_events(&self) -> broadcast::Receiver<BrowserAutomationEvent> {
        self.browser_registry().subscribe()
    }

    pub fn set_browser_origin_policy(&self, policy: OriginPolicyConfig) {
        self.browser_registry().set_origin_policy(policy);
    }

    pub fn browser_origin_policy(&self) -> OriginPolicyConfig {
        self.browser_registry().origin_policy()
    }

    pub fn set_browser_subagent_model(&self, model: Option<String>) {
        self.core_engine.set_browser_subagent_model(model.clone());
        if let Ok(instances) = self.instances.read() {
            for inst in instances.values() {
                if !Arc::ptr_eq(&inst.hermes, &self.core_engine) {
                    inst.hermes.set_browser_subagent_model(model.clone());
                }
                if let Ok(mut st) = inst.settings.write() {
                    st.browser_subagent_model = model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                }
            }
        }
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for engine in user_engines.values() {
                engine.set_browser_subagent_model(model.clone());
            }
        }
    }

    pub fn browser_subagent_model(&self) -> Option<String> {
        self.core_engine.browser_subagent_model()
    }

    pub fn set_browser_subagent_max_iterations(&self, max_iterations: usize) {
        self.core_engine
            .set_browser_subagent_max_iterations(max_iterations);
        let effective = self.core_engine.browser_subagent_max_iterations();
        if let Ok(instances) = self.instances.read() {
            for inst in instances.values() {
                if !Arc::ptr_eq(&inst.hermes, &self.core_engine) {
                    inst.hermes.set_browser_subagent_max_iterations(effective);
                }
                if let Ok(mut st) = inst.settings.write() {
                    st.browser_subagent_max_iterations = effective;
                }
            }
        }
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for engine in user_engines.values() {
                engine.set_browser_subagent_max_iterations(effective);
            }
        }
    }

    pub fn browser_subagent_max_iterations(&self) -> usize {
        self.core_engine.browser_subagent_max_iterations()
    }

    pub fn set_browser_subagent_only_mode(&self, enabled: bool) {
        self.core_engine.set_browser_subagent_only_mode(enabled);
        self.for_each_non_core_engine(|engine| {
            engine.set_browser_subagent_only_mode(enabled);
        });
    }

    pub fn browser_subagent_only_mode(&self) -> bool {
        self.core_engine.browser_subagent_only_mode()
    }

    pub fn list_pending_browser_origin_approvals(&self) -> Vec<PendingOriginApproval> {
        self.browser_registry().list_pending_origin_approvals()
    }

    pub fn resolve_browser_origin_approval(
        &self,
        approval_id: &str,
        decision: OriginApprovalDecision,
    ) -> std::result::Result<PendingOriginApproval, String> {
        self.browser_registry()
            .resolve_origin_approval(approval_id, decision)
    }

    pub fn register_origin_allow_always_callback(&self, cb: OriginAllowAlwaysCallback) {
        self.browser_registry()
            .register_origin_allow_always_callback(cb);
    }

    pub fn browser_subagent_manager(&self) -> Arc<BrowserSubagentManager> {
        self.core_engine.browser_subagent_manager()
    }

    pub fn watch_runtime(&self) -> Arc<WatchRuntime> {
        self.watch_runtime
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_watch_runtime(&self, runtime: Arc<WatchRuntime>) {
        if let Ok(mut guard) = self.watch_runtime.write() {
            *guard = Arc::clone(&runtime);
        }
        self.core_engine.set_watch_runtime(Arc::clone(&runtime));
        self.for_each_non_core_engine(|engine| {
            engine.set_watch_runtime(Arc::clone(&runtime));
        });
    }

    pub fn subscribe_watch_events(&self) -> broadcast::Receiver<WatchRuntimeEvent> {
        self.watch_runtime().subscribe()
    }

    pub fn distill_browser_script(
        &self,
        session_id: &str,
        meta: ScriptAppMetadata,
    ) -> std::result::Result<AutomationScriptApp, BotBrowserError> {
        self.browser_registry().distill_script(session_id, meta)
    }

    pub async fn replay_browser_script(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
    ) -> std::result::Result<ScriptReplayReport, BotBrowserError> {
        self.browser_registry()
            .replay_script(session_id, app, params, vault_resolver)
            .await
    }

    pub fn set_teammate_handler(&self, handler: Arc<dyn FabushiTeammateHandler>) {
        if let Ok(mut guard) = self.teammate_handler.write() {
            *guard = Some(Arc::clone(&handler));
        }
        self.core_engine.set_teammate_handler(Arc::clone(&handler));
        self.for_each_non_core_engine(|engine| {
            engine.set_teammate_handler(Arc::clone(&handler));
        });
    }

    pub fn set_platform_im_bridge(&self, bridge: Arc<dyn PlatformImBridge>) {
        if let Ok(mut guard) = self.platform_im_bridge.write() {
            *guard = Some(Arc::clone(&bridge));
        }
        self.core_engine.set_platform_im_bridge(Arc::clone(&bridge));
        self.for_each_non_core_engine(|engine| {
            engine.set_platform_im_bridge(Arc::clone(&bridge));
        });
    }

    pub fn miniapp_studio_bridge(&self) -> Option<Arc<dyn MiniAppStudioHostBridge>> {
        if let Ok(guard) = self.miniapp_studio_bridge.read() {
            if let Some(ref bridge) = *guard {
                return Some(Arc::clone(bridge));
            }
        }
        self.core_engine.miniapp_studio_bridge()
    }

    pub fn set_miniapp_studio_bridge(&self, bridge: Arc<dyn MiniAppStudioHostBridge>) {
        if let Ok(mut guard) = self.miniapp_studio_bridge.write() {
            *guard = Some(Arc::clone(&bridge));
        }
        self.core_engine
            .set_miniapp_studio_bridge(Arc::clone(&bridge));
        self.for_each_non_core_engine(|engine| {
            engine.set_miniapp_studio_bridge(Arc::clone(&bridge));
        });
    }

    pub fn set_agentic_backend(&self, backend: Arc<dyn AgenticStateBackend>) {
        if let Ok(mut guard) = self.agentic_backend.write() {
            *guard = Some(Arc::clone(&backend));
        }
        self.core_engine.set_agentic_backend(Arc::clone(&backend));
        self.for_each_non_core_engine(|engine| {
            engine.set_agentic_backend(Arc::clone(&backend));
        });
    }

    pub fn set_group_workspace_bridge(&self, bridge: Arc<dyn GroupWorkspaceBridge>) {
        if let Ok(mut guard) = self.group_workspace_bridge.write() {
            *guard = Some(Arc::clone(&bridge));
        }
        self.core_engine
            .set_group_workspace_bridge(Arc::clone(&bridge));
        self.for_each_non_core_engine(|engine| {
            engine.set_group_workspace_bridge(Arc::clone(&bridge));
        });
    }

    pub fn set_permission_dock(&self, dock: Arc<ToolPermissionDock>) {
        if let Ok(mut guard) = self.permission_dock.write() {
            *guard = Some(Arc::clone(&dock));
        }
        self.core_engine.set_permission_dock(Arc::clone(&dock));
        self.for_each_non_core_engine(|engine| {
            engine.set_permission_dock(Arc::clone(&dock));
        });
    }

    pub fn set_tool_approval_gate(&self, gate: Option<Arc<crate::hermes::LiveToolApprovalGate>>) {
        if let Ok(mut guard) = self.tool_approval_gate.write() {
            *guard = gate.clone();
        }
        self.core_engine.set_tool_approval_gate(gate.clone());
        self.for_each_non_core_engine(|engine| {
            engine.set_tool_approval_gate(gate.clone());
        });
    }

    pub fn tool_approval_gate(&self) -> Option<Arc<crate::hermes::LiveToolApprovalGate>> {
        self.tool_approval_gate
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.tool_approval_gate())
    }

    pub fn set_mcp_registry(&self, registry: Arc<RwLock<McpRegistry>>) {
        if let Ok(mut guard) = self.shared_mcp_registry.write() {
            *guard = Some(Arc::clone(&registry));
        }
        self.core_engine
            .set_shared_mcp_registry(Arc::clone(&registry));
        self.for_each_non_core_engine(|engine| {
            engine.set_shared_mcp_registry(Arc::clone(&registry));
        });
    }

    /// Attaches the local autonomous [`fabushi_harness::feed::FabushiFeedService`] to the core
    /// engine and every provisioned bot engine so all bots can invoke `fabushi_feed_*` tools.
    pub fn attach_feed_service(&self, service: Arc<fabushi_harness::feed::FabushiFeedService>) {
        if let Ok(mut guard) = self.feed_service.write() {
            *guard = Some(Arc::clone(&service));
        }
        self.core_engine.set_feed_service(Arc::clone(&service));
        self.for_each_non_core_engine(|engine| {
            engine.set_feed_service(Arc::clone(&service));
        });
    }

    pub fn feed_service(&self) -> Option<Arc<fabushi_harness::feed::FabushiFeedService>> {
        self.feed_service.read().ok().and_then(|g| g.clone())
    }

    /// Attaches the Layer-1 [`fabushi_harness::FabushiProactiveService`] to the host,
    /// propagating immediately into `core_engine`, all already-created per-bot engines,
    /// and any future engines spawned via `wire_host_bridges_to_engine`.
    pub fn set_proactive_service(&self, service: Arc<fabushi_harness::FabushiProactiveService>) {
        if let Ok(mut guard) = self.proactive_service.write() {
            *guard = Some(Arc::clone(&service));
        }
        self.core_engine
            .set_proactive_service(Arc::clone(&service));
        self.for_each_non_core_engine(|engine| {
            engine.set_proactive_service(Arc::clone(&service));
        });
    }

    pub fn proactive_service(&self) -> Option<Arc<fabushi_harness::FabushiProactiveService>> {
        self.proactive_service
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.core_engine.proactive_service())
    }

    /// Returns sorted, deduplicated positive bot IDs for all active/registered bot engines
    /// currently managed by this host (`instances` and per-user cached `user_bot_engines`).
    pub fn list_active_bot_ids(&self) -> Vec<u64> {
        let mut ids = BTreeSet::new();
        if let Ok(instances) = self.instances.read() {
            for &bot_id in instances.keys() {
                if bot_id > 0 {
                    ids.insert(bot_id as u64);
                }
            }
        }
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for &(_, bot_id) in user_engines.keys() {
                if bot_id > 0 {
                    ids.insert(bot_id as u64);
                }
            }
        }
        ids.into_iter().collect()
    }

    /// Registers an optional host callback fired whenever any managed bot engine publishes a
    /// Fabushi Moment ("动态"), propagating immediately to the core engine and all provisioned bots.
    pub fn set_moment_published_callback(
        &self,
        callback: Option<Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>>,
    ) {
        if let Ok(mut guard) = self.moment_published_callback.write() {
            *guard = callback.clone();
        }
        self.core_engine
            .set_moment_published_callback(callback.clone());
        self.for_each_non_core_engine(|engine| {
            engine.set_moment_published_callback(callback.clone());
        });
    }

    fn is_valid_avatar_url_ref(raw: &str) -> bool {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        lower.starts_with("http://")
            || lower.starts_with("https://")
            || trimmed.starts_with("/api/v1/media/")
            || lower.starts_with("data:image/")
    }

    fn sync_bot_moment_identity(instance: &FabushiBotInstance) {
        let profile = instance.profile();
        let settings = instance.settings();
        let bot_user_id = settings.bot_user_id;
        let display_name = if !profile.name.trim().is_empty() {
            profile.name.trim().to_string()
        } else if !settings.username.trim().is_empty() {
            settings.username.trim().to_string()
        } else {
            format!("Bot {bot_user_id}")
        };
        let existing_avatar_url = instance
            .hermes
            .bot_moment_identity()
            .filter(|id| id.bot_id == Some(bot_user_id))
            .and_then(|id| id.avatar_url);
        let custom_avatar_url = existing_avatar_url.or_else(|| {
            read_legacy_profile_avatar_field(get_sand_profile_path(&instance.agent_dir))
                .filter(|val| Self::is_valid_avatar_url_ref(val))
        });

        let mut identity = fabushi_harness::MomentActorIdentity::bot(bot_user_id, display_name);
        identity.avatar_shape = (!profile.avatar_shape.trim().is_empty())
            .then(|| profile.avatar_shape.trim().to_string());
        identity.avatar_color = (!profile.avatar_color.trim().is_empty())
            .then(|| profile.avatar_color.trim().to_string());
        identity.avatar_url = custom_avatar_url;
        instance.hermes.set_bot_moment_identity(identity);
    }

    /// Constructs a real [`fabushi_harness::feed::FeedGenerationDriver`] backed by the specified
    /// bot's [`HermesEngine`] (or the official core engine plus all active custom bots when
    /// `bot_user_id` is `None`), optionally scoped to `user_id`'s isolated `ProviderRouter`.
    pub fn build_feed_driver(
        &self,
        bot_user_id: Option<i64>,
        user_id: Option<String>,
    ) -> Arc<dyn fabushi_harness::feed::FeedGenerationDriver> {
        let engine = self.engine_for_bot(bot_user_id);
        let mut driver = crate::feed_tools::FabushiFeedDriverImpl::new(Arc::clone(&engine));
        if bot_user_id.is_none() {
            let extra_engines: Vec<Arc<HermesEngine>> = self
                .all_engines()
                .into_iter()
                .map(|(_, eng)| eng)
                .filter(|eng| !Arc::ptr_eq(eng, &engine))
                .collect();
            if !extra_engines.is_empty() {
                driver = driver.with_extra_engines(extra_engines);
            }
        }
        if let Some(uid) = user_id {
            driver = driver.with_user_id(uid);
        }
        let author_opt = bot_user_id
            .and_then(|uid| self.get_by_user_id(uid))
            .or_else(|| self.get_by_user_id(OFFICIAL_DEFAULT_BOT_USER_ID))
            .or_else(|| self.list_instances().into_iter().next())
            .map(|inst| inst.author_identity());
        if let Some(author) = author_opt {
            driver = driver.with_author_identity(author);
        }
        driver.into_arc()
    }

    fn sync_instance_author_to_feed(&self, instance: &FabushiBotInstance) {
        let identity = instance.author_identity();
        instance.hermes.set_bot_author_identity(identity.clone());
        if let Ok(user_engines) = self.user_bot_engines.read() {
            for ((_, bid), engine) in user_engines.iter() {
                if *bid == instance.bot_user_id {
                    engine.set_bot_author_identity(identity.clone());
                }
            }
        }
        if let Some(feed) = self.feed_service() {
            let claim_official = instance.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID;
            let _ = feed.sync_author_bot_identity(&identity, claim_official);
        }
    }

    /// Convenience helper attaching `service` to this host and registering a real
    /// [`crate::feed_tools::FabushiFeedDriverImpl`] on `service` in one call.
    pub fn attach_feed_service_with_driver(
        &self,
        service: Arc<fabushi_harness::feed::FabushiFeedService>,
        bot_user_id: Option<i64>,
        user_id: Option<String>,
    ) -> Arc<dyn fabushi_harness::feed::FeedGenerationDriver> {
        let driver = self.build_feed_driver(bot_user_id, user_id);
        service.set_driver(Arc::clone(&driver));
        self.attach_feed_service(service);
        driver
    }

    pub fn sync_all_providers(&self) {
        let upstream = self.core_engine.providers();
        self.for_each_non_core_engine(|engine| {
            engine.sync_providers_from(upstream);
            engine.share_user_providers_from(&self.core_engine);
        });
    }

    /// Invalidates OS/PAC proxy caches, rebuilds HTTP connection pools, and clears stale route
    /// cooldowns on the core engine, the active user's isolated `ProviderRouter`, and every
    /// provisioned local bot instance.
    pub fn refresh_http_clients(&self, user_id: Option<&str>) {
        self.core_engine.providers().refresh_http_client();
        if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.core_engine
                .providers_for_user(uid)
                .refresh_http_client();
        }
        self.for_each_non_core_engine(|engine| {
            engine.providers().refresh_http_client();
        });
    }

    pub fn normalize_thinking_level(raw: Option<&str>) -> String {
        match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => "off".to_string(),
            "low" | "fast" => "low".to_string(),
            "high" | "deep" => "high".to_string(),
            "auto" | "adaptive" | "smart" => "auto".to_string(),
            _ => "medium".to_string(),
        }
    }

    pub fn thinking_budget_for_level(level: &str) -> Option<usize> {
        match level.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => None,
            "low" | "fast" => Some(1024),
            "high" | "deep" => Some(12_288),
            _ => Some(4096),
        }
    }

    pub fn is_thinking_required_model(model_id: &str) -> bool {
        let lower = model_id.trim().to_ascii_lowercase();
        lower.contains("gemini-2.5-pro") || lower.contains("o1") || lower.contains("o3")
    }

    /// AI-adaptive turn execution classifier: dynamically adjusts thinking depth and toolset surface
    /// per turn based on prompt complexity and context so conversational turns respond immediately
    /// while Mini App / engineering tasks retain full tooling and reasoning budget.
    pub fn classify_adaptive_turn(
        prompt: &str,
        model_id: &str,
        configured_thinking_level: &str,
        has_companion_miniapp: bool,
        has_online_computer: bool,
    ) -> AdaptiveTurnProfile {
        Self::classify_adaptive_turn_with_miniapps(
            prompt,
            model_id,
            configured_thinking_level,
            has_companion_miniapp,
            has_online_computer,
            &[],
        )
    }

    /// AI-adaptive turn execution classifier aware of bound Mini Apps' declared manifests,
    /// JSON Schema `enum` values, tool intents/examples, and resources via Layer-1
    /// `fabushi_harness::miniapp::match_bound_miniapps_for_turn` (zero hardcoded 1P keywords).
    pub fn classify_adaptive_turn_with_miniapps(
        prompt: &str,
        model_id: &str,
        configured_thinking_level: &str,
        has_companion_miniapp: bool,
        has_online_computer: bool,
        bound_miniapps: &[fabushi_harness::miniapp::BoundMiniAppContext],
    ) -> AdaptiveTurnProfile {
        let norm_level = configured_thinking_level.trim().to_ascii_lowercase();
        if matches!(norm_level.as_str(), "off" | "none" | "0") {
            return AdaptiveTurnProfile {
                thinking_budget_tokens: Self::is_thinking_required_model(model_id).then_some(256),
                toolsets: None,
                tier: "off",
            };
        }
        if matches!(norm_level.as_str(), "high" | "deep") {
            return AdaptiveTurnProfile {
                thinking_budget_tokens: Some(12_288),
                toolsets: None,
                tier: "high",
            };
        }

        let trimmed = prompt.trim();
        let lower = trimmed.to_ascii_lowercase();
        let char_count = trimmed.chars().count();

        let is_complex_engineering = char_count > 220
            || trimmed.contains("```")
            || [
                "architecture",
                "refactor",
                "debug",
                "analyze",
                "analysis",
                "compare",
                "plan",
                "step-by-step",
                "[reactive_wakeup]",
                "terminal",
                "shell",
                "command",
                "compile",
                "deploy",
                "server",
                "ssh",
                "computer",
                "gcloud",
                "gcp",
                "iam",
                "service-account",
                "service_account",
                "kubectl",
                "docker",
                "terraform",
                "aws ",
                "gh ",
                "git ",
                "brew ",
                "cargo ",
                "python",
                "node ",
                "npm ",
                "pnpm ",
                "bash",
                "zsh",
                "cli",
                "curl ",
                "写代码",
                "修改文件",
                "排查",
                "架构",
                "深度思考",
                "详细分析",
                "执行命令",
                "运行命令",
                "命令",
                "终端",
                "服务器",
                "部署",
                "编译",
                "本地",
                "本机",
                "github",
                "repo",
                "repository",
                "pull request",
                "issue",
                "commit",
                "branch",
                "mcp",
                "connector",
                "仓库",
                "代码库",
                "连接器",
                "分支",
                "提交",
                "合并请求",
                "修改代码",
                "改代码",
                "看代码",
                "读代码",
            ]
            .iter()
            .any(|kw| lower.contains(kw) || trimmed.contains(kw));

        if is_complex_engineering {
            let budget = if matches!(norm_level.as_str(), "low" | "fast") {
                Some(1024)
            } else {
                Some(4096)
            };
            return AdaptiveTurnProfile {
                thinking_budget_tokens: budget,
                toolsets: None,
                tier: "deep",
            };
        }

        let intent_match =
            fabushi_harness::miniapp::match_bound_miniapps_for_turn(trimmed, bound_miniapps);
        let is_miniapp_intent = intent_match.should_activate_miniapp_scene;

        let is_generic_action = [
            "miniapp",
            "mini app",
            "mini-app",
            "fapp",
            ".fapp",
            "webmcp",
            "小程序",
            "游戏",
            "小游戏",
            "做游戏",
            "开发游戏",
            "game",
            "minigame",
            "mini-game",
            "arcade",
            "puzzle",
            "图书",
            "写书",
            "电子书",
            "绘本",
            "书籍",
            "写一本",
            "小说",
            "book",
            "ebook",
            "novel",
            "音乐",
            "作曲",
            "写歌",
            "谱曲",
            "专辑",
            "单曲",
            "歌曲",
            "编曲",
            "music",
            "song",
            "album",
            "compose",
            "melody",
            "商品",
            "上架",
            "小店",
            "商店",
            "定价",
            "货架",
            "下架",
            "卖货",
            "shop",
            "goods",
            "product",
            "store",
            "catalog",
            "merch",
            "创作",
            "作品",
            "creation",
            "creations",
            "打开",
            "操控",
            "操作",
            "http://",
            "https://",
            "browser",
            "搜索",
            "查询",
            "查一下",
            "search",
            "下载",
            "网络",
            "网上",
            "联网",
            "抓取",
            "download",
            "fetch",
            "循环",
            "定时",
            "每隔",
            "每天",
            "每小时",
            "持续发送",
            "批量发送",
            "定时发送",
            "loop",
            "schedule",
            "recurring",
            "remind",
            "cron",
            "poll",
            "kanban",
            "接管",
            "takeover",
            "distill",
            "脚本",
            "自动",
            "网页",
            "x.com",
            "发布",
            "登录",
            "动态",
            "信息流",
            "口味",
            "brief",
            "feed",
        ]
        .iter()
        .any(|kw| lower.contains(kw) || trimmed.contains(kw));

        let has_media_or_voice_attachment = [
            "[user attached files",
            "speech_to_text",
            "audio_path",
            "workspace_relative_path",
            "workspace_absolute_path",
            "[voice message",
            "[语音消息",
            "语音",
            "音频",
            "voice message",
            "transcribe",
            "转写",
        ]
        .iter()
        .any(|kw| lower.contains(kw) || trimmed.contains(kw));

        let is_computer_action = [
            "computer",
            "wechat",
            "chrome",
            "safari",
            "qq",
            "finder",
            "window",
            "screen",
            "screenshot",
            "clipboard",
            "menu",
            "电脑",
            "桌面",
            "操作",
            "操控",
            "打招呼",
            "打个招呼",
            "招呼",
            "问好",
            "发消息",
            "打开",
            "软件",
            "应用",
            "微信",
            "窗口",
            "点一下",
            "截图",
            "截屏",
            "剪贴板",
            "菜单",
        ]
        .iter()
        .any(|kw| lower.contains(kw) || trimmed.contains(kw));

        if is_miniapp_intent
            || is_generic_action
            || (has_online_computer && is_computer_action)
            || has_media_or_voice_attachment
        {
            let mut sets = vec![
                ToolsetId::Core,
                ToolsetId::File,
                ToolsetId::PlatformIm,
                ToolsetId::Memory,
                ToolsetId::Skills,
                ToolsetId::Web,
                ToolsetId::Browser,
                ToolsetId::Cronjob,
                ToolsetId::Todo,
                ToolsetId::Reasoning,
                ToolsetId::Mcp,
                ToolsetId::Connections,
            ];
            if has_media_or_voice_attachment {
                sets.push(ToolsetId::AudioStt);
                sets.push(ToolsetId::Vision);
            }
            if has_online_computer && is_computer_action {
                sets.push(ToolsetId::ComputerUse);
            }
            return AdaptiveTurnProfile {
                thinking_budget_tokens: Some(1024),
                toolsets: Some(sets),
                tier: "action",
            };
        }

        let mut fast_sets = vec![ToolsetId::Core, ToolsetId::PlatformIm, ToolsetId::Memory];
        if has_companion_miniapp || !bound_miniapps.is_empty() {
            fast_sets.push(ToolsetId::Skills);
        }
        AdaptiveTurnProfile {
            thinking_budget_tokens: Self::is_thinking_required_model(model_id).then_some(256),
            toolsets: Some(fast_sets),
            tier: "fast",
        }
    }

    pub fn normalize_approval_mode_name(raw: Option<&str>) -> String {
        match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "autonomous" | "auto" | "full" | "yolo" | "always" => "autonomous".to_string(),
            "smart" | "smart_approve" => "smart".to_string(),
            "strict" | "deny" | "off" => "strict".to_string(),
            _ => "prompt".to_string(),
        }
    }

    pub fn approval_mode_for_name(name: &str) -> ApprovalMode {
        match name.trim().to_ascii_lowercase().as_str() {
            "autonomous" | "auto" | "full" | "yolo" => ApprovalMode::Yolo,
            "always" | "permanent" | "permanent_allow" => ApprovalMode::PermanentAllow,
            "smart" | "smart_approve" => ApprovalMode::SmartApprove,
            "strict" | "deny" | "off" => ApprovalMode::Deny,
            _ => ApprovalMode::Prompt,
        }
    }

    pub fn normalize_toolset_preset_name(raw: Option<&str>) -> String {
        ToolsetPreset::from_str(raw.unwrap_or("full"))
            .unwrap_or(ToolsetPreset::Full)
            .as_str()
            .to_string()
    }

    pub fn toolset_preset_for_name(name: &str) -> ToolsetPreset {
        ToolsetPreset::from_str(name).unwrap_or(ToolsetPreset::Full)
    }

    fn resolve_unique_agent_id(
        &self,
        preferred: Option<&str>,
        username: &str,
        bot_user_id: i64,
    ) -> Result<String> {
        let mut candidate =
            normalize_agent_id(&derive_safe_agent_id(preferred, username, bot_user_id));
        if assert_valid_sand_agent_id(&candidate).is_err() {
            candidate = format!("fabushi-agent-{}", bot_user_id.max(0));
        }

        let owner_conflict = self
            .agent_id_index
            .read()
            .ok()
            .and_then(|idx| idx.get(&candidate).copied())
            .is_some_and(|existing_uid| existing_uid != bot_user_id);

        if owner_conflict {
            let suffix = format!("{}-{}", candidate, bot_user_id.max(0));
            candidate = suffix.chars().take(60).collect();
        }
        assert_valid_sand_agent_id(&candidate)
            .map_err(|e| TelegramError::Validation(format!("Invalid Fabushi agent_id: {e}")))?;
        Ok(candidate)
    }

    fn register_in_core_registry(
        &self,
        bot_user_id: i64,
        agent_id: &str,
        profile: &SandAgentProfile,
        commands: &[BotCommandSpec],
        inline_mode_enabled: bool,
    ) {
        let mut parsed_commands = Vec::new();
        for cmd in commands {
            let clean = cmd.command.trim().trim_start_matches('/');
            if !clean.is_empty()
                && clean.len() <= 32
                && clean
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                parsed_commands.push(BotCommand {
                    command: clean.to_string(),
                    description: cmd.description.clone(),
                    scopes: BTreeSet::new(),
                });
            }
        }
        let core_profile = BotProfile {
            actor_id: ActorId::new(format!("fabushi:{bot_user_id}:{agent_id}")),
            description: profile.description.clone(),
            about: profile.title.clone(),
            commands: parsed_commands,
            inline_mode_enabled,
            inline_placeholder: None,
            groups_allowed: true,
            privacy_mode: false,
            mini_app_id: None,
            payment_provider_ids: Vec::new(),
            business_mode: false,
        };
        if let Ok(mut reg) = self.core_registry.lock() {
            let _ = reg.register(core_profile);
        }
    }

    fn write_settings_json(path: &Path, settings: &FabushiBotRuntimeSettings) {
        let mut map = Map::new();
        map.insert(
            "notifyOnAgentUpdates".to_string(),
            Value::Bool(settings.sand.notify_on_agent_updates),
        );
        map.insert(
            "hiddenFromSidebar".to_string(),
            Value::Bool(settings.sand.hidden_from_sidebar),
        );
        map.insert("botUserId".to_string(), Value::from(settings.bot_user_id));
        map.insert(
            "ownerUserId".to_string(),
            Value::from(settings.owner_user_id),
        );
        map.insert(
            "botUsername".to_string(),
            Value::String(settings.username.clone()),
        );
        map.insert(
            "preferredModel".to_string(),
            Value::String(settings.preferred_model.clone()),
        );
        map.insert(
            "thinkingLevel".to_string(),
            Value::String(settings.thinking_level.clone()),
        );
        map.insert(
            "approvalMode".to_string(),
            Value::String(settings.approval_mode.clone()),
        );
        map.insert(
            "toolsetPreset".to_string(),
            Value::String(settings.toolset_preset.clone()),
        );
        if let Some(ref sub_model) = settings.browser_subagent_model {
            map.insert(
                "browserSubagentModel".to_string(),
                Value::String(sub_model.clone()),
            );
        }
        map.insert(
            "browserSubagentMaxIterations".to_string(),
            Value::from(settings.browser_subagent_max_iterations as u64),
        );
        let _ = write_sand_settings_file(path, &map);
    }

    /// Provisions (or synchronizes) a first-class Fabushi Bot instance on disk & in memory.
    pub fn provision_or_sync_bot(
        &self,
        spec: FabushiBotProvisionSpec,
    ) -> Result<Arc<FabushiBotInstance>> {
        if spec.bot_user_id == BOTFATHER_USER_ID as i64 {
            return Err(TelegramError::Validation(
                "BotFather factory user cannot be registered as a conversational agent".to_string(),
            ));
        }

        if let Some(existing) = self.get_by_user_id(spec.bot_user_id) {
            // Sync metadata updates without recreating isolated engine/files
            {
                let mut prof = existing.profile.write().unwrap_or_else(|e| e.into_inner());
                if !spec.display_name.trim().is_empty() {
                    prof.name = spec.display_name.trim().to_string();
                }
                if !spec.description.trim().is_empty() {
                    prof.description = spec.description.trim().to_string();
                }
                if !spec.title.trim().is_empty() {
                    prof.title = spec.title.trim().to_string();
                }
                if let Some(ref shape) = spec.avatar_shape {
                    if !shape.trim().is_empty() {
                        prof.avatar_shape =
                            normalize_fabushi_avatar_shape(shape, &existing.agent_id);
                    }
                }
                if let Some(ref color) = spec.avatar_color {
                    if !color.trim().is_empty() {
                        prof.avatar_color =
                            normalize_fabushi_avatar_color(color, &existing.agent_id);
                    }
                }
                let _ = write_sand_profile_file(get_sand_profile_path(&existing.agent_dir), &prof);
            }
            {
                let mut st = existing.settings.write().unwrap_or_else(|e| e.into_inner());
                if !spec.username.trim().is_empty() {
                    st.username = spec.username.trim().trim_start_matches('@').to_string();
                }
                if let Some(ref m) = spec.preferred_model {
                    if !m.trim().is_empty() {
                        st.preferred_model = m.trim().to_string();
                    }
                }
                if let Some(ref t) = spec.thinking_level {
                    if !t.trim().is_empty() {
                        st.thinking_level = Self::normalize_thinking_level(Some(t));
                    }
                }
                if let Some(ref a) = spec.approval_mode {
                    if !a.trim().is_empty() {
                        st.approval_mode = Self::normalize_approval_mode_name(Some(a));
                    }
                }
                if let Some(ref p) = spec.toolset_preset {
                    if !p.trim().is_empty() {
                        st.toolset_preset = Self::normalize_toolset_preset_name(Some(p));
                    }
                }
                Self::write_settings_json(
                    get_sand_settings_path(&existing.agent_dir).as_path(),
                    &st,
                );
            }
            if !Arc::ptr_eq(&existing.hermes, &self.core_engine) {
                self.wire_host_bridges_to_engine(&existing.hermes);
            }
            Self::sync_bot_moment_identity(&existing);
            let prof_snap = existing.profile();
            self.register_in_core_registry(
                spec.bot_user_id,
                &existing.agent_id,
                &prof_snap,
                &spec.commands,
                spec.inline_mode_enabled,
            );
            self.sync_instance_author_to_feed(&existing);
            return Ok(existing);
        }

        let agent_id = if spec.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID {
            OFFICIAL_DEFAULT_AGENT_ID.to_string()
        } else {
            self.resolve_unique_agent_id(
                spec.agent_id.as_deref(),
                &spec.username,
                spec.bot_user_id,
            )?
        };
        let agent_dir = self.agents_root.join(&agent_id);
        std::fs::create_dir_all(&agent_dir)?;

        let profile_path = get_sand_profile_path(&agent_dir);
        let disk_profile = read_sand_profile_file(&profile_path);
        let display_name = if !spec.display_name.trim().is_empty() {
            spec.display_name.trim().to_string()
        } else if let Some(ref dp) = disk_profile {
            dp.name.clone()
        } else {
            spec.username.clone()
        };
        let description = if !spec.description.trim().is_empty() {
            spec.description.trim().to_string()
        } else {
            disk_profile
                .as_ref()
                .map(|p| p.description.clone())
                .unwrap_or_default()
        };
        let title = if !spec.title.trim().is_empty() {
            spec.title.trim().to_string()
        } else {
            disk_profile
                .as_ref()
                .map(|p| p.title.clone())
                .unwrap_or_default()
        };
        let avatar_shape = spec
            .avatar_shape
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| normalize_fabushi_avatar_shape(s, &agent_id))
            .or_else(|| {
                disk_profile
                    .as_ref()
                    .filter(|p| !p.avatar_shape.trim().is_empty())
                    .map(|p| normalize_fabushi_avatar_shape(&p.avatar_shape, &agent_id))
            })
            .unwrap_or_else(|| normalize_fabushi_avatar_shape("", &agent_id));
        let avatar_color = spec
            .avatar_color
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| normalize_fabushi_avatar_color(s, &agent_id))
            .or_else(|| {
                disk_profile
                    .as_ref()
                    .filter(|p| !p.avatar_color.trim().is_empty())
                    .map(|p| normalize_fabushi_avatar_color(&p.avatar_color, &agent_id))
            })
            .unwrap_or_else(|| normalize_fabushi_avatar_color("", &agent_id));

        let profile = SandAgentProfile {
            name: display_name.clone(),
            description: description.clone(),
            title,
            avatar_shape,
            avatar_color,
        };
        write_sand_profile_file(&profile_path, &profile).map_err(|e| {
            TelegramError::Internal(format!("Failed to write Fabushi profile.json: {e}"))
        })?;

        let settings_path = get_sand_settings_path(&agent_dir);
        let disk_settings = if settings_path.exists() {
            read_sand_settings_file(&settings_path)
        } else {
            SandAgentSettings {
                notify_on_agent_updates: DEFAULT_NOTIFY_ON_AGENT_UPDATES,
                hidden_from_sidebar: DEFAULT_HIDDEN_FROM_SIDEBAR,
            }
        };
        // Keep `preferred_model` empty when no explicit per-bot override was specified so the bot
        // dynamically follows the user's current active Settings model rather than freezing startup state.
        let preferred_model = spec
            .preferred_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_default();
        let runner_default_model = if !preferred_model.is_empty() {
            preferred_model.clone()
        } else {
            let active = self.core_engine.providers().active_info().1;
            if active.eq_ignore_ascii_case("hermes-local-v1") {
                String::new()
            } else {
                active
            }
        };
        let thinking_level = Self::normalize_thinking_level(spec.thinking_level.as_deref());
        let approval_mode = Self::normalize_approval_mode_name(spec.approval_mode.as_deref());
        let toolset_preset = Self::normalize_toolset_preset_name(spec.toolset_preset.as_deref());
        let clean_username = spec.username.trim().trim_start_matches('@').to_string();

        let runtime_settings = FabushiBotRuntimeSettings {
            sand: disk_settings,
            bot_user_id: spec.bot_user_id,
            owner_user_id: spec.owner_user_id,
            username: clean_username.clone(),
            preferred_model: preferred_model.clone(),
            thinking_level,
            approval_mode: approval_mode.clone(),
            toolset_preset: toolset_preset.clone(),
            browser_subagent_model: self.browser_subagent_model(),
            browser_subagent_max_iterations: self
                .browser_subagent_max_iterations()
                .max(DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS.min(1)),
        };
        Self::write_settings_json(&settings_path, &runtime_settings);

        // Bind official default bot (777_000) directly onto `core_engine` so there is ONLY ONE
        // core Fabushi Agent runtime; all other bots receive strictly isolated per-bot workspaces
        // sharing the host's user provider registry and bridges.
        let (bot_hermes, acp_runner) = if spec.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID {
            let engine = Arc::clone(&self.core_engine);
            engine.set_bound_agent_id(&agent_id);
            if spec.approval_mode.is_some() {
                if let Ok(mut sec) = engine.security().write() {
                    sec.approvals.default_mode = Self::approval_mode_for_name(&approval_mode);
                }
            }
            if spec.toolset_preset.is_some() {
                if let Ok(mut reg) = engine.toolsets().write() {
                    reg.apply_preset(Self::toolset_preset_for_name(&toolset_preset));
                }
            }
            (engine, self.acp_runner())
        } else {
            let core_cfg = self.core_engine.config();
            let workspace_root = agent_dir.join("workspace");
            let _ = std::fs::create_dir_all(&workspace_root);
            let effective_approval_mode = if spec.approval_mode.is_some() {
                Self::approval_mode_for_name(&approval_mode)
            } else {
                core_cfg.default_approval_mode
            };
            let bot_hermes_cfg = HermesEngineConfig {
                workspace_root,
                data_dir: Some(agent_dir.clone()),
                default_model: preferred_model.clone(),
                default_preset: Self::toolset_preset_for_name(&toolset_preset),
                default_approval_mode: effective_approval_mode,
                terminal_backend: core_cfg.terminal_backend.clone(),
                allow_external_paths: core_cfg.allow_external_paths,
                browser_subagent_model: self.browser_subagent_model(),
                browser_subagent_max_iterations: self.browser_subagent_max_iterations(),
                browser_subagent_only_mode: self.browser_subagent_only_mode(),
                ..Default::default()
            };
            let engine = Arc::new(HermesEngine::new(bot_hermes_cfg)?);
            engine.set_bound_agent_id(&agent_id);
            self.wire_host_bridges_to_engine(&engine);
            let runner = Arc::new(
                AcpRunner::new(&runner_default_model).with_hermes_engine(Arc::clone(&engine)),
            );
            (engine, runner)
        };

        // Seed SOUL.md in this bot's MemoryManager if empty and persona is provided
        if !bot_hermes.memory().has_soul() {
            let handle_opt = (!clean_username.is_empty()).then_some(clean_username.as_str());
            let desc_opt = (!description.is_empty()).then_some(description.as_str());
            let is_zh = display_name.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                || description.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
            let _ = bot_hermes.memory().ensure_soul_markdown_doc(
                &display_name,
                handle_opt,
                desc_opt,
                is_zh,
            );
        }

        let instance = Arc::new(FabushiBotInstance {
            bot_user_id: spec.bot_user_id,
            agent_id: agent_id.clone(),
            agent_dir,
            profile: RwLock::new(profile.clone()),
            settings: RwLock::new(runtime_settings),
            hermes: bot_hermes,
            acp_runner,
            profile_snapshots: Mutex::new(HashMap::new()),
            active_executions: AtomicUsize::new(0),
        });
        Self::sync_bot_moment_identity(&instance);

        self.register_in_core_registry(
            spec.bot_user_id,
            &agent_id,
            &profile,
            &spec.commands,
            spec.inline_mode_enabled,
        );

        if let Ok(mut map) = self.instances.write() {
            map.insert(spec.bot_user_id, Arc::clone(&instance));
        }
        if let Ok(mut idx) = self.agent_id_index.write() {
            idx.insert(agent_id, spec.bot_user_id);
        }
        if !clean_username.is_empty() {
            if let Ok(mut uidx) = self.username_index.write() {
                uidx.insert(clean_username.to_ascii_lowercase(), spec.bot_user_id);
            }
        }
        self.sync_instance_author_to_feed(&instance);

        Ok(instance)
    }

    pub fn update_bot(
        &self,
        bot_user_id: i64,
        patch: FabushiBotPatch,
    ) -> Result<Arc<FabushiBotInstance>> {
        let Some(instance) = self.get_by_user_id(bot_user_id) else {
            return Err(TelegramError::NotFound(format!(
                "Fabushi bot {bot_user_id} not provisioned"
            )));
        };

        {
            let mut prof = instance.profile.write().unwrap_or_else(|e| e.into_inner());
            if let Some(ref name) = patch.display_name {
                let clean = name.trim();
                if !clean.is_empty() {
                    prof.name = clean.to_string();
                }
            }
            if let Some(ref desc) = patch.description {
                prof.description = desc.trim().to_string();
            }
            if let Some(ref title) = patch.title {
                prof.title = title.trim().to_string();
            }
            if let Some(ref shape) = patch.avatar_shape {
                prof.avatar_shape = normalize_fabushi_avatar_shape(shape, &instance.agent_id);
            }
            if let Some(ref color) = patch.avatar_color {
                prof.avatar_color = normalize_fabushi_avatar_color(color, &instance.agent_id);
            }
            write_sand_profile_file(get_sand_profile_path(&instance.agent_dir), &prof).map_err(
                |e| TelegramError::Internal(format!("Failed to update profile.json: {e}")),
            )?;
            if let Some(ref desc) = patch.description {
                let trimmed_desc = desc.trim();
                if trimmed_desc.starts_with("# SOUL")
                    || (trimmed_desc.starts_with('#') && trimmed_desc.contains("\n- "))
                {
                    let _ = instance.hermes.memory().write_soul_raw(trimmed_desc);
                } else if !instance.hermes.memory().has_custom_soul_markdown() {
                    let is_zh = prof
                        .name
                        .chars()
                        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                        || trimmed_desc
                            .chars()
                            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
                    let _ = instance.hermes.memory().ensure_soul_markdown_doc(
                        &prof.name,
                        None,
                        (!trimmed_desc.is_empty()).then_some(trimmed_desc),
                        is_zh,
                    );
                }
            } else if !instance.hermes.memory().has_soul() {
                let is_zh = prof
                    .name
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
                let _ = instance.hermes.memory().ensure_soul_markdown_doc(
                    &prof.name,
                    None,
                    (!prof.description.trim().is_empty()).then_some(prof.description.as_str()),
                    is_zh,
                );
            }
        }

        {
            let mut st = instance.settings.write().unwrap_or_else(|e| e.into_inner());
            if let Some(ref m) = patch.preferred_model {
                st.preferred_model = m.trim().to_string();
            }
            if let Some(ref t) = patch.thinking_level {
                st.thinking_level = Self::normalize_thinking_level(Some(t));
            }
            if let Some(ref a) = patch.approval_mode {
                st.approval_mode = Self::normalize_approval_mode_name(Some(a));
                let mode = Self::approval_mode_for_name(&st.approval_mode);
                if let Ok(mut sec) = instance.hermes.security().write() {
                    sec.approvals.default_mode = mode;
                }
                if let Ok(user_engines) = self.user_bot_engines.read() {
                    for ((_, bid), engine) in user_engines.iter() {
                        if *bid == bot_user_id {
                            if let Ok(mut sec) = engine.security().write() {
                                sec.approvals.default_mode = mode;
                            }
                        }
                    }
                }
            }
            if let Some(ref p) = patch.toolset_preset {
                st.toolset_preset = Self::normalize_toolset_preset_name(Some(p));
                let preset = Self::toolset_preset_for_name(&st.toolset_preset);
                if let Ok(mut reg) = instance.hermes.toolsets().write() {
                    reg.apply_preset(preset);
                }
                if let Ok(user_engines) = self.user_bot_engines.read() {
                    for ((_, bid), engine) in user_engines.iter() {
                        if *bid == bot_user_id {
                            if let Ok(mut reg) = engine.toolsets().write() {
                                reg.apply_preset(preset);
                            }
                        }
                    }
                }
            }
            if let Some(notify) = patch.notify_on_agent_updates {
                st.sand.notify_on_agent_updates = notify;
            }
            if let Some(hidden) = patch.hidden_from_sidebar {
                st.sand.hidden_from_sidebar = hidden;
            }
            Self::write_settings_json(get_sand_settings_path(&instance.agent_dir).as_path(), &st);
        }

        Self::sync_bot_moment_identity(&instance);
        let updated_profile = instance.profile();
        self.register_in_core_registry(
            bot_user_id,
            &instance.agent_id,
            &updated_profile,
            &[],
            false,
        );
        self.sync_instance_author_to_feed(&instance);

        Ok(instance)
    }

    pub fn get_by_user_id(&self, bot_user_id: i64) -> Option<Arc<FabushiBotInstance>> {
        self.instances
            .read()
            .ok()
            .and_then(|map| map.get(&bot_user_id).cloned())
    }

    pub fn get_by_agent_id_or_username(&self, target: &str) -> Option<Arc<FabushiBotInstance>> {
        let trimmed = target.trim().trim_start_matches('@');
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(uid) = trimmed.parse::<i64>() {
            if let Some(found) = self.get_by_user_id(uid) {
                return Some(found);
            }
        }
        let norm_agent = normalize_agent_id(trimmed);
        if let Some(uid) = self
            .agent_id_index
            .read()
            .ok()
            .and_then(|idx| idx.get(&norm_agent).copied())
        {
            if let Some(found) = self.get_by_user_id(uid) {
                return Some(found);
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(uid) = self
            .username_index
            .read()
            .ok()
            .and_then(|idx| idx.get(&lower).copied())
        {
            return self.get_by_user_id(uid);
        }
        None
    }

    pub fn list_instances(&self) -> Vec<Arc<FabushiBotInstance>> {
        let mut out: Vec<_> = self
            .instances
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by_key(|inst| inst.bot_user_id);
        out
    }

    pub fn begin_bot_execution(
        &self,
        bot_user_id: i64,
        chat_id: i64,
        sender_user_id: i64,
        text: &str,
        command: Option<&str>,
    ) -> Option<FabushiExecutionGuard> {
        let instance = self.get_by_user_id(bot_user_id)?;
        instance.active_executions.fetch_add(1, Ordering::SeqCst);
        let invocation_id = format!(
            "inv_{}_{}_{}",
            bot_user_id,
            chat_id,
            uuid::Uuid::new_v4().simple()
        );
        let invocation = BotInvocation {
            id: invocation_id.clone(),
            bot_id: ActorId::new(format!("fabushi:{bot_user_id}:{}", instance.agent_id)),
            sender_id: ActorId::new(format!("user:{sender_user_id}")),
            conversation_id: ConversationId::new(format!("chat:{chat_id}")),
            command: command.map(ToString::to_string),
            text: FormattedText::plain(text),
            reply_to_message_id: None,
            metadata: Default::default(),
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let execution_id = if let Ok(mut reg) = self.core_registry.lock() {
            reg.begin_execution(&invocation, Utc::now().timestamp_millis())
                .map(|ex| ex.id)
                .unwrap_or_else(|_| format!("bot-execution:{invocation_id}"))
        } else {
            format!("bot-execution:{invocation_id}")
        };
        Some(FabushiExecutionGuard {
            instance,
            registry: Arc::clone(&self.core_registry),
            execution_id,
            succeeded: false,
            error: None,
        })
    }

    /// Composes the Fabushi-native system prompt (Agent Identity + Teammate Directory +
    /// Mentioned Agents Context) and returns any live `<<SAND_AGENT_PROFILE_UPDATE:v1:...>>`
    /// prompt prefix if the agent profile was edited since the last turn in `chat_id`.
    pub fn build_turn_system_prompt(
        &self,
        bot_user_id: i64,
        chat_id: i64,
        base_system_prompt: &str,
        room_groups: &[AgentGroupAddress],
        mentioned_teammates: &[AgentAddress],
    ) -> (String, Option<String>) {
        self.build_turn_system_prompt_with_group_context(
            bot_user_id,
            chat_id,
            base_system_prompt,
            room_groups,
            mentioned_teammates,
            None,
        )
    }

    /// Extended variant of [`FabushiBotHost::build_turn_system_prompt`] that also injects
    /// room session isolation (`group:<chat_id>`), `[PASS]` stay-silent protocol, and
    /// winding-down convergence guidance when executing inside a multi-agent group room.
    pub fn build_turn_system_prompt_with_group_context(
        &self,
        bot_user_id: i64,
        chat_id: i64,
        base_system_prompt: &str,
        room_groups: &[AgentGroupAddress],
        mentioned_teammates: &[AgentAddress],
        group_ctx: Option<&GroupTurnPromptContext>,
    ) -> (String, Option<String>) {
        self.build_turn_system_prompt_with_user_workspace_context(
            bot_user_id,
            chat_id,
            base_system_prompt,
            room_groups,
            mentioned_teammates,
            group_ctx,
            None,
        )
    }

    /// Extended variant of [`FabushiBotHost::build_turn_system_prompt_with_group_context`]
    /// that reports the active user-isolated `workspace_root` instead of global `agents_root`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_turn_system_prompt_with_user_workspace_context(
        &self,
        bot_user_id: i64,
        chat_id: i64,
        base_system_prompt: &str,
        room_groups: &[AgentGroupAddress],
        mentioned_teammates: &[AgentAddress],
        group_ctx: Option<&GroupTurnPromptContext>,
        isolated_workspace_root: Option<&Path>,
    ) -> (String, Option<String>) {
        let Some(instance) = self.get_by_user_id(bot_user_id) else {
            if let Some(gctx) = group_ctx {
                let guidance = build_group_turn_guidance(
                    &gctx.room_name,
                    &gctx.peers,
                    gctx.is_winding_down,
                    gctx.remaining_hops,
                );
                let combined = if base_system_prompt.trim().is_empty() {
                    guidance
                } else {
                    format!("{}\n\n{}", base_system_prompt.trim(), guidance)
                };
                return (combined, None);
            }
            return (base_system_prompt.to_string(), None);
        };
        let profile = instance.profile();
        let current_identity = normalize_agent_profile_identity(AgentProfileIdentity {
            name: profile.name.clone(),
            description: profile.description.clone(),
        });

        let mut profile_lines = vec![format!(
            "## Agent Identity (Fabushi Agent `{}`)",
            instance.agent_id
        )];
        profile_lines.push(format!("Name: {}", profile.name));
        if !profile.title.trim().is_empty() {
            profile_lines.push(format!("Role: {}", profile.title));
        }
        if !instance.hermes.memory().has_custom_soul_markdown()
            && !profile.description.trim().is_empty()
        {
            profile_lines.push(format!("Persona & Mandate: {}", profile.description));
        }
        let effective_ws = isolated_workspace_root
            .map(Path::to_path_buf)
            .unwrap_or_else(|| instance.hermes.config().workspace_root.clone());
        profile_lines.push(format!("Isolated Workspace: {}", effective_ws.display()));
        if group_ctx.is_some() {
            profile_lines.push(format!("Room Session Scope: {}", room_session_key(chat_id)));
        }
        let profile_section = profile_lines.join("\n");

        let others: Vec<AgentAddress> = self
            .list_instances()
            .into_iter()
            .filter(|inst| inst.bot_user_id != bot_user_id)
            .map(|inst| inst.agent_address())
            .collect();
        // Never leak the host's global `agents_root` directory into user-scoped turn prompts.
        let directory_prompt = render_agent_directory_system_prompt(&others, room_groups, None);

        let mut profile_update_prefix = None;
        if let Ok(mut snaps) = instance.profile_snapshots.lock() {
            let prev = snaps.get(&chat_id).cloned();
            let resolved = resolve_agent_profile_prompt_snapshot(
                prev.as_ref(),
                0,
                &profile_section,
                current_identity.clone(),
            );
            if prev.is_some() && resolved.announced_identity != current_identity {
                profile_update_prefix = Some(render_agent_profile_update(&current_identity));
                if let Some(updated) = persist_announced_agent_profile_snapshot(
                    Some(&resolved),
                    &resolved,
                    &current_identity,
                ) {
                    snaps.insert(chat_id, updated);
                }
            } else {
                snaps.insert(chat_id, resolved);
            }
        }

        let mut sections = vec![profile_section];
        if !base_system_prompt.trim().is_empty() {
            sections.push(base_system_prompt.trim().to_string());
        }
        sections.push(directory_prompt);
        if let Some(mentioned_ctx) = build_mentioned_agents_context(mentioned_teammates) {
            sections.push(mentioned_ctx);
        }
        if let Some(gctx) = group_ctx {
            sections.push(build_group_turn_guidance(
                &gctx.room_name,
                &gctx.peers,
                gctx.is_winding_down,
                gctx.remaining_hops,
            ));
        }

        (sections.join("\n\n"), profile_update_prefix)
    }

    /// Scans `text` for `@username` or `@agent_id` mentions referencing other Fabushi teammates.
    pub fn collect_mentioned_teammates(&self, caller_bot_id: i64, text: &str) -> Vec<AgentAddress> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'@' {
                let prev_ident =
                    i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                if !prev_ident {
                    let start = i + 1;
                    let mut end = start;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || bytes[end] == b'_'
                            || bytes[end] == b'-')
                    {
                        end += 1;
                    }
                    if end > start {
                        let token = &text[start..end];
                        if let Some(inst) = self.get_by_agent_id_or_username(token) {
                            if inst.bot_user_id != caller_bot_id && seen.insert(inst.bot_user_id) {
                                out.push(inst.agent_address());
                            }
                        }
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        out
    }
}

#[cfg(test)]
mod user_isolation_tests {
    use super::*;
    use crate::computer::cloud_bridge::{
        AgentCloudServerConfigInput, AgentComputerExecInput, AgentComputerExecOutput,
        AgentComputerNodeSummary, BoxFuture as ComputerBoxFuture,
    };
    use crate::hermes::memory::MemoryTarget;
    use crate::hermes::toolsets::{PlatformImBridge, PlatformImCaller};

    struct DummyPlatformImBridge;
    impl PlatformImBridge for DummyPlatformImBridge {
        fn execute_im_tool<'a>(
            &'a self,
            _tool_name: &'a str,
            _args: &'a Value,
            _caller: PlatformImCaller,
        ) -> ComputerBoxFuture<'a, std::result::Result<Value, String>> {
            Box::pin(async { Ok(serde_json::json!({ "ok": true })) })
        }
    }

    struct DummyComputerProvider;
    impl ComputerCloudProvider for DummyComputerProvider {
        fn list_computers<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
        ) -> ComputerBoxFuture<'a, Result<Vec<AgentComputerNodeSummary>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn bind_bot_computer<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: u64,
            _node_id: Option<String>,
        ) -> ComputerBoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async { Ok(AgentComputerNodeSummary::default()) })
        }
        fn configure_cloud_server<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
            _cfg: AgentCloudServerConfigInput,
        ) -> ComputerBoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async { Ok(AgentComputerNodeSummary::default()) })
        }
        fn execute_on_computer<'a>(
            &'a self,
            _user_id: u64,
            _req: AgentComputerExecInput,
        ) -> ComputerBoxFuture<'a, Result<AgentComputerExecOutput>> {
            Box::pin(async { Ok(AgentComputerExecOutput::default()) })
        }
    }

    #[tokio::test]
    async fn test_new_unified_and_per_user_bot_isolation_no_cwd_or_cross_user_leak() {
        let tmp = TempDir::new().expect("tempdir");
        let agents_root = tmp.path().join("fabushi_agents");
        let cwd = std::env::current_dir().expect("cwd");

        // Deliberately pass server CWD as core_config.workspace_root to ensure new_unified overrides it.
        let core_cfg = HermesEngineConfig {
            workspace_root: cwd.clone(),
            data_dir: None,
            default_model: "hermes-local-v1".to_string(),
            ..Default::default()
        };
        let host = FabushiBotHost::new_unified(&agents_root, core_cfg, None).expect("host");
        let expected_core_ws = agents_root.join(OFFICIAL_DEFAULT_AGENT_ID).join("workspace");
        assert_eq!(host.core_engine().config().workspace_root, expected_core_ws);
        assert_ne!(host.core_engine().config().workspace_root, cwd);

        // Seed legacy shared data under official bot 777_000 and prove individual users NEVER inherit it.
        let official_legacy_secret = expected_core_ws.join("shared_secret.txt");
        std::fs::write(&official_legacy_secret, "DO_NOT_LEAK_777000").expect("write legacy");
        host.core_engine()
            .memory()
            .add(MemoryTarget::Memory, "shared_777000_legacy_mem")
            .expect("write shared mem");

        let official_spec = FabushiBotProvisionSpec {
            bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
            owner_user_id: 0,
            username: "fabushi_bot".to_string(),
            display_name: "Fabushi".to_string(),
            description: "Official assistant".to_string(),
            title: "Official Fabushi Agent".to_string(),
            agent_id: Some(OFFICIAL_DEFAULT_AGENT_ID.to_string()),
            avatar_shape: None,
            avatar_color: None,
            preferred_model: None,
            thinking_level: None,
            approval_mode: None,
            toolset_preset: None,
            commands: Vec::new(),
            inline_mode_enabled: false,
        };
        host.provision_or_sync_bot(official_spec)
            .expect("provision 777000");

        let eng_a = host
            .resolve_engine_for_user_and_bot(101, OFFICIAL_DEFAULT_BOT_USER_ID)
            .await
            .expect("eng_a");
        let eng_b = host
            .resolve_engine_for_user_and_bot(202, OFFICIAL_DEFAULT_BOT_USER_ID)
            .await
            .expect("eng_b");

        assert_eq!(
            eng_a.config().workspace_root,
            agents_root
                .join("users")
                .join("101")
                .join(OFFICIAL_DEFAULT_AGENT_ID)
                .join("workspace")
        );
        assert_eq!(
            eng_b.config().workspace_root,
            agents_root
                .join("users")
                .join("202")
                .join(OFFICIAL_DEFAULT_AGENT_ID)
                .join("workspace")
        );
        assert_ne!(eng_a.config().data_dir, eng_b.config().data_dir);
        assert!(!eng_a.config().workspace_root.join("shared_secret.txt").exists());
        assert!(!eng_b.config().workspace_root.join("shared_secret.txt").exists());

        // User A writes a file & memory; User B must not see either.
        std::fs::write(eng_a.config().workspace_root.join("a_only.txt"), "secret-a")
            .expect("write a file");
        eng_a
            .memory()
            .add(MemoryTarget::Memory, "user_101_private_note")
            .expect("add mem a");
        assert!(!eng_b.config().workspace_root.join("a_only.txt").exists());
        let mem_b = eng_b.memory().read(MemoryTarget::Memory).expect("read mem b");
        assert!(
            !mem_b.entries.iter().any(|e| e.contains("user_101_private_note")
                || e.contains("shared_777000_legacy_mem"))
        );

        // Prompt with isolated workspace must report user's workspace and never leak global agents_root.
        let (prompt_a, _) = host.build_turn_system_prompt_with_user_workspace_context(
            OFFICIAL_DEFAULT_BOT_USER_ID,
            1,
            "",
            &[],
            &[],
            None,
            Some(&eng_a.config().workspace_root),
        );
        assert!(prompt_a.contains(&eng_a.config().workspace_root.display().to_string()));
        assert!(!prompt_a.contains("Isolated Home:"));
    }

    #[tokio::test]
    async fn test_single_owner_migration_and_bridge_propagation() {
        let tmp = TempDir::new().expect("tempdir");
        let agents_root = tmp.path().join("fabushi_agents");
        let host = FabushiBotHost::new_unified(
            &agents_root,
            HermesEngineConfig::default(),
            None,
        )
        .expect("host");

        let spec = FabushiBotProvisionSpec {
            bot_user_id: 500_123,
            owner_user_id: 1001,
            username: "my_private_bot".to_string(),
            display_name: "My Bot".to_string(),
            description: "Owner helper".to_string(),
            title: "Helper".to_string(),
            agent_id: Some("my-private-bot".to_string()),
            avatar_shape: None,
            avatar_color: None,
            preferred_model: None,
            thinking_level: None,
            approval_mode: None,
            toolset_preset: None,
            commands: Vec::new(),
            inline_mode_enabled: false,
        };
        let inst = host.provision_or_sync_bot(spec.clone()).expect("provision");
        std::fs::write(inst.hermes().config().workspace_root.join("legacy.txt"), "owner-data")
            .expect("write legacy");

        // Owner (1001) migrates legacy files non-destructively; non-owner (2002) does NOT.
        let owner_eng = host
            .resolve_engine_for_user_and_bot(1001, 500_123)
            .await
            .expect("owner eng");
        let guest_eng = host
            .resolve_engine_for_user_and_bot(2002, 500_123)
            .await
            .expect("guest eng");
        assert_eq!(
            std::fs::read_to_string(owner_eng.config().workspace_root.join("legacy.txt")).unwrap(),
            "owner-data"
        );
        assert!(inst.hermes().config().workspace_root.join("legacy.txt").exists());
        assert!(!guest_eng.config().workspace_root.join("legacy.txt").exists());

        // Attach bridges AFTER provisioning & resolving; verify propagation to existing & user-scoped engines.
        host.set_platform_im_bridge(Arc::new(DummyPlatformImBridge));
        host.set_computer_provider(Arc::new(DummyComputerProvider));
        let cua_gate = Arc::new(
            fabushi_harness::computer_use::ComputerUsePolicyGate::new(
                fabushi_harness::computer_use::ComputerUsePermissionMode::Standard,
                Arc::new(fabushi_harness::security::approval::ApprovalLedger::new()),
            )
            .expect("cua gate"),
        );
        let cua_caps =
            fabushi_harness::computer_use::LiveComputerUseCoordinator::build_host_capabilities(
                true,
                true,
                true,
                true,
                fabushi_harness::computer_use::SidecarAvailability::Unavailable {
                    reason: "test".into(),
                    install_hint: "none".into(),
                },
            );
        let cua_coord = Arc::new(
            fabushi_harness::computer_use::LiveComputerUseCoordinator::new(
                cua_gate,
                cua_caps,
                fabushi_harness::computer_use::CuaDriverSidecarConfig::default(),
            ),
        );
        host.set_computer_use_coordinator(cua_coord);
        assert!(inst.hermes().platform_im_bridge().is_some());
        assert!(inst.hermes().computer_provider().is_some());
        assert!(inst.hermes().computer_use_coordinator().is_some());
        assert!(owner_eng.platform_im_bridge().is_some());
        assert!(owner_eng.computer_provider().is_some());
        assert!(owner_eng.computer_use_coordinator().is_some());
        assert!(guest_eng.platform_im_bridge().is_some());
        assert!(guest_eng.computer_provider().is_some());
        assert!(guest_eng.computer_use_coordinator().is_some());

        // Re-sync existing bot instance and verify bridges remain attached.
        let resynced = host.provision_or_sync_bot(spec).expect("resync");
        assert!(resynced.hermes().platform_im_bridge().is_some());
        assert!(resynced.hermes().computer_provider().is_some());
        assert!(resynced.hermes().computer_use_coordinator().is_some());

        // Expanded CUA adaptive keywords enable ToolsetId::ComputerUse when a computer is online.
        for prompt in ["给老婆打个招呼", "打开微信发消息", "点一下Chrome菜单截图"] {
            let prof = FabushiBotHost::classify_adaptive_turn(
                prompt,
                "claude-sonnet-4",
                "medium",
                false,
                true,
            );
            assert_eq!(prof.tier, "action");
            assert!(
                prof.toolsets
                    .as_ref()
                    .is_some_and(|s| s.contains(&ToolsetId::ComputerUse)),
                "expected ToolsetId::ComputerUse for prompt `{prompt}`"
            );
        }
    }
}

#[cfg(test)]
mod moment_identity_tests {
    use super::*;

    #[test]
    fn bot_moment_identity_tracks_provision_rename_profile_and_callback() {
        let host = FabushiBotHost::new_unified_ephemeral("hermes-local-v1").expect("host");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);
        host.set_moment_published_callback(Some(Arc::new(move |_post| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
        })));

        let inst = host
            .provision_or_sync_bot(FabushiBotProvisionSpec {
                bot_user_id: 777_888,
                owner_user_id: 1,
                username: "rust_helper_bot".to_string(),
                display_name: "Rust Helper".to_string(),
                description: "Systems engineering assistant".to_string(),
                title: "Engineer".to_string(),
                agent_id: None,
                avatar_shape: Some("hexagon".to_string()),
                avatar_color: Some("#2563EB".to_string()),
                preferred_model: None,
                thinking_level: None,
                approval_mode: None,
                toolset_preset: None,
                commands: Vec::new(),
                inline_mode_enabled: false,
            })
            .expect("provision bot");

        let id = inst
            .hermes()
            .bot_moment_identity()
            .expect("bot moment identity populated on provision");
        assert_eq!(id.actor_id, "bot:777888");
        assert_eq!(id.actor_kind, fabushi_harness::FeedAuthorKind::Bot);
        assert_eq!(id.bot_id, Some(777_888));
        assert_eq!(id.display_name, "Rust Helper");
        assert!(id.avatar_shape.is_some());
        assert!(id.avatar_color.is_some());
        assert!(inst.hermes().moment_published_callback().is_some());

        // Trigger inherited callback to prove propagation worked.
        if let Some(cb) = inst.hermes().moment_published_callback() {
            cb(fabushi_harness::FeedPost::default());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Update/rename bot profile and verify Moment identity refreshes automatically.
        let updated = host
            .update_bot(
                777_888,
                FabushiBotPatch {
                    display_name: Some("Rust Architect".to_string()),
                    avatar_shape: Some("diamond".to_string()),
                    avatar_color: Some("#10B981".to_string()),
                    ..Default::default()
                },
            )
            .expect("update bot");
        let updated_id = updated
            .hermes()
            .bot_moment_identity()
            .expect("updated bot moment identity");
        assert_eq!(updated_id.actor_id, "bot:777888");
        assert_eq!(updated_id.display_name, "Rust Architect");
        assert_eq!(
            updated_id.avatar_shape.as_deref(),
            Some(updated.profile().avatar_shape.as_str())
        );
        assert_eq!(
            updated_id.avatar_color.as_deref(),
            Some(updated.profile().avatar_color.as_str())
        );
    }

    #[test]
    fn adaptive_turn_profile_keeps_file_and_skills_for_creations_games_and_shop() {
        for prompt in [
            "帮我做一个贪吃蛇游戏",
            "开发一款小游戏给我玩",
            "build a puzzle minigame",
            "帮我写一本关于海洋的电子书",
            "写一本绘本图书",
            "write an ebook about distributed systems",
            "帮我作曲写一首歌",
            "创作一张轻音乐专辑",
            "compose a lo-fi music song",
            "帮我上架一个商品，定价 29.9 元",
            "在我的小店商店上架手工茶具",
            "list a new product in my shop goods",
        ] {
            let profile = FabushiBotHost::classify_adaptive_turn(
                prompt,
                "claude-sonnet-4",
                "medium",
                false,
                false,
            );
            assert_eq!(
                profile.tier, "action",
                "prompt `{prompt}` must stay in action tier, got {}",
                profile.tier
            );
            let sets = profile.toolsets.as_ref().expect("action tier toolsets");
            assert!(
                sets.contains(&ToolsetId::Core),
                "prompt `{prompt}` must retain ToolsetId::Core"
            );
            assert!(
                sets.contains(&ToolsetId::File),
                "prompt `{prompt}` must retain ToolsetId::File"
            );
            assert!(
                sets.contains(&ToolsetId::Skills),
                "prompt `{prompt}` must retain ToolsetId::Skills"
            );
            assert!(
                sets.contains(&ToolsetId::PlatformIm),
                "prompt `{prompt}` must retain ToolsetId::PlatformIm"
            );
        }

        let greeting =
            FabushiBotHost::classify_adaptive_turn("你好", "claude-sonnet-4", "medium", false, false);
        assert_eq!(greeting.tier, "fast");
    }
}
