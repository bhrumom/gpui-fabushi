//! Unified server-side `FabushiHarnessService` consolidating per-account agent runtimes,
//! `FabushiStateDb`, `FabushiMemoryService`, progressive `FabushiToolCatalog`, `FabushiMcpHub`,
//! `ApprovalLedger`, canonical `Fabushi` brand configuration resolution (`~/.fabushi/` and
//! `FABUSHI_*` with read-only legacy fallback), and per-user `FabushiServerOps` workspaces.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::{http::StatusCode, response::Response};
use fabushi_harness::brand::{
    BRAND_NAME, BrandConfigPaths, BrandEnvResolver, PRIMARY_ENV_PREFIX, PathSource,
};
use fabushi_harness::feed::FabushiFeedService;
use fabushi_harness::mcp::{
    FabushiMcpHub, McpRegisteredTool, McpServerDescriptor, McpServerHealth, McpToolRiskLevel,
};
use fabushi_harness::memory::{FabushiMemoryService, L1MemoryLimits};
use fabushi_harness::proactive::{
    FabushiProactiveService, ProactiveEvent, register_proactive_tools_into_catalog,
};
use fabushi_harness::scheduler::{FabushiScheduler, SchedulerConfig};
use fabushi_harness::security::BotPolicyStore;
use fabushi_harness::security::approval::ApprovalLedger;
use fabushi_harness::server_ops::{FabushiServerOps, LOCAL_EXECUTION_HOST_ID};
use fabushi_harness::storage::FabushiStateDb;
use fabushi_harness::tools::catalog::{
    FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};
use fabushi_harness::workflows::{
    ExecutionSurface, FabushiWorkflowService, SafeWorkflowHttpClient, VaultWorkflowSecretResolver,
    WorkflowBootRecoveryReport, WorkflowEventSink, WorkflowRuntimeEvent,
};
use gpui_telegram_agent::hermes::toolsets::{ToolsetId, all_builtin_tool_specs};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::fabushi_harness_contracts::{
    FABUSHI_CANONICAL_API_PREFIX, FABUSHI_DEPRECATED_API_PREFIXES, FabushiDeprecatedPrefixDto,
    FabushiHarnessApprovalSummaryDto, FabushiHarnessBrandPathsDto, FabushiHarnessHealthDto,
    FabushiHarnessOverviewDto, FabushiHarnessToolCatalogResponse, FabushiHarnessToolHitDto,
    FabushiHarnessToolSummaryDto,
};
use parking_lot::RwLock;
use serde_json::Value;

use crate::config::ServerConfig;

/// Core high-frequency tools exposed directly in Tier-1 prompts; all remaining built-in
/// and external MCP tools stay in Tier-2 deferred discovery to prevent prompt schema bloat.
const DIRECT_CORE_TOOL_NAMES: &[&str] = &[
    "toolset_list",
    "read_file",
    "write_file",
    "patch",
    "search_files",
    "terminal",
    "web_search",
    "web_extract",
    "memory",
    "delegate_subagent",
    "session_search",
    "todo",
    "clarify",
    "fabushi_moment_publish",
];

/// Per-user account-isolated Fabushi harness operations handle backed by one per-user
/// `FabushiStateDb` + `FabushiMemoryService` + `FabushiServerOps` + `FabushiFeedService`
/// + `FabushiProactiveService`.
pub struct FabushiUserWorkspace {
    pub user_id: UserId,
    pub data_dir: PathBuf,
    pub webhook_base_url: String,
    pub state_db: Arc<FabushiStateDb>,
    pub policy_store: Arc<BotPolicyStore>,
    pub scheduler: Arc<FabushiScheduler>,
    pub memory: Arc<FabushiMemoryService>,
    pub ops: Arc<FabushiServerOps>,
    pub feed: Arc<FabushiFeedService>,
    pub proactive_service: Arc<FabushiProactiveService>,
    pub im_links: Arc<RwLock<HashMap<String, i64>>>,
    schedulers_started: AtomicBool,
}

impl FabushiUserWorkspace {
    /// Idempotently starts the per-user autonomous editorial feed scheduler, the proactive
    /// butler scheduler, and the background mirror forwarding `ProactiveEvent::MomentPublished`
    /// into `ServerDatabase` (`fabushi_moments_posts`) whenever a Tokio runtime is active.
    pub fn ensure_schedulers_started(self: &Arc<Self>, db: &crate::db::ServerDatabase) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self
            .schedulers_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        if let Err(err) = self
            .feed
            .start_autonomous_scheduler_on(Arc::clone(&self.scheduler), &rt)
        {
            tracing::warn!(
                user_id = self.user_id.0,
                phase = "user_workspace_feed_scheduler",
                error = %err,
                "Failed to start per-user autonomous feed scheduler"
            );
        }
        if let Err(err) = self.proactive_service.start_scheduler() {
            tracing::warn!(
                user_id = self.user_id.0,
                phase = "user_workspace_proactive_scheduler",
                error = %err,
                "Failed to start per-user proactive butler scheduler"
            );
        }
        spawn_proactive_moment_mirror_task(
            &rt,
            &self.proactive_service,
            &self.feed,
            db.clone(),
            Some(self.user_id.0 as i64),
        );
    }
}

fn spawn_proactive_moment_mirror_task(
    rt: &tokio::runtime::Handle,
    proactive: &Arc<FabushiProactiveService>,
    feed: &Arc<FabushiFeedService>,
    db: crate::db::ServerDatabase,
    owner_user_id: Option<i64>,
) {
    let mut rx = proactive.subscribe();
    let weak_feed = Arc::downgrade(feed);
    let weak_proactive = Arc::downgrade(proactive);
    rt.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ProactiveEvent::MomentPublished {
                    commitment_id,
                    post_id,
                    archetype,
                    ..
                }) => {
                    let Some(feed_arc) = weak_feed.upgrade() else {
                        break;
                    };
                    if let Ok(Some(post)) = feed_arc.get_post(&post_id) {
                        crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_butler_meta(
                            &db,
                            owner_user_id,
                            Some(feed_arc.as_ref()),
                            &post,
                            Some(archetype.as_str()),
                            commitment_id.as_deref(),
                        );
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!(
                        owner_user_id = ?owner_user_id,
                        skipped,
                        "Proactive Moment mirror task lagged behind event bus"
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
            if weak_proactive.strong_count() == 0 {
                break;
            }
        }
    });
}

/// Resolved brand/bootstrap settings produced via `fabushi_harness::brand` with
/// `FABUSHI_*` precedence and read-only legacy fallback (`ORCA_*`, `HERMES_*`, `OPENBOT_*`).
#[derive(Debug, Clone)]
pub struct ResolvedHarnessBootstrap {
    pub brand_paths: Option<BrandConfigPaths>,
    pub data_root: PathBuf,
    pub workspace_root: PathBuf,
    pub agent_users_root: Option<PathBuf>,
    pub host_id: String,
    pub allow_loopback_oauth: bool,
    pub in_memory_mode: bool,
    pub env_sources: BTreeMap<String, String>,
}

/// Resolves unified harness bootstrap paths & flags using `BrandConfigPaths` and
/// `BrandEnvResolver` (`FABUSHI_*` primary, read-only fallback to legacy prefixes).
pub fn resolve_harness_bootstrap_with_env<F>(
    config: &ServerConfig,
    lookup: F,
) -> Result<(ResolvedHarnessBootstrap, Option<Arc<tempfile::TempDir>>), String>
where
    F: Fn(&str) -> Option<String>,
{
    let brand_paths = BrandConfigPaths::detect_with_env(&lookup);
    let mut env_sources = BTreeMap::new();
    let mut temp_dir: Option<Arc<tempfile::TempDir>> = None;

    let (data_root, workspace_root, agent_users_root) =
        if let Some(resolved) = BrandEnvResolver::resolve_with_lookup("DATA_DIR", &lookup) {
            env_sources.insert("DATA_DIR".to_string(), resolved.key);
            let root = PathBuf::from(resolved.value.trim());
            let users_root = (!config.is_in_memory()).then(|| root.join("agents").join("users"));
            (root.clone(), root, users_root)
        } else if !config.is_in_memory() {
            let db_path = PathBuf::from(config.resolve_db_path());
            let parent = db_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let harness_root = parent.join("fabushi_harness");
            let legacy_orca_dir = parent.join("orca");
            let ws_root = if legacy_orca_dir.exists() {
                legacy_orca_dir
            } else {
                harness_root.join("workspaces")
            };
            (
                harness_root,
                ws_root,
                Some(parent.join("fabushi_agents").join("users")),
            )
        } else {
            let td = tempfile::Builder::new()
                .prefix("fabushi_harness_inmem_")
                .tempdir()
                .map_err(|e| format!("Failed to create ephemeral Fabushi harness tempdir: {e}"))?;
            let root = td.path().to_path_buf();
            let ws_root = root.join("workspaces");
            temp_dir = Some(Arc::new(td));
            (root, ws_root, None)
        };

    let host_id = if let Some(resolved) = BrandEnvResolver::resolve_with_lookup("HOST_ID", &lookup)
    {
        env_sources.insert("HOST_ID".to_string(), resolved.key);
        resolved.value.trim().to_string()
    } else {
        LOCAL_EXECUTION_HOST_ID.to_string()
    };

    let offline_test = lookup("GPUI_OFFLINE_TEST")
        .map(|v| v.trim() == "1")
        .unwrap_or(false);
    let allow_loopback_env = if let Some(resolved) =
        BrandEnvResolver::resolve_with_lookup("ALLOW_LOOPBACK_OAUTH", &lookup)
    {
        env_sources.insert("ALLOW_LOOPBACK_OAUTH".to_string(), resolved.key);
        matches!(
            resolved.value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    } else {
        false
    };

    Ok((
        ResolvedHarnessBootstrap {
            brand_paths,
            data_root,
            workspace_root,
            agent_users_root,
            host_id,
            allow_loopback_oauth: offline_test || allow_loopback_env,
            in_memory_mode: config.is_in_memory(),
            env_sources,
        },
        temp_dir,
    ))
}

/// Returns true when `FABUSHI_ENABLE_PUBLIC_CLOUD_FALLBACK` (or legacy fallback prefix) is set.
pub fn public_cloud_fallback_env_configured() -> bool {
    BrandEnvResolver::resolve("ENABLE_PUBLIC_CLOUD_FALLBACK").is_some()
}

/// Unified server-side Fabushi Agent Harness coordinator mounted on `AppState::harness`.
pub struct FabushiHarnessService {
    bootstrap: ResolvedHarnessBootstrap,
    server_db: crate::db::ServerDatabase,
    state_db: Arc<FabushiStateDb>,
    memory_service: Arc<FabushiMemoryService>,
    bot_policies: Arc<BotPolicyStore>,
    workflow_service: Arc<FabushiWorkflowService>,
    workflow_scheduler_started: AtomicBool,
    feed_service: Arc<FabushiFeedService>,
    proactive_service: Arc<FabushiProactiveService>,
    feed_proactive_started: AtomicBool,
    approvals: Arc<ApprovalLedger>,
    tool_catalog: Arc<RwLock<FabushiToolCatalog>>,
    mcp_hub: Arc<FabushiMcpHub>,
    fabushi_bots: Arc<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
    user_agents: Arc<RwLock<HashMap<u64, Arc<gpui_telegram_agent::hermes::HermesEngine>>>>,
    user_workspaces: Arc<RwLock<HashMap<u64, Arc<FabushiUserWorkspace>>>>,
    webhook_owners: Arc<RwLock<HashMap<String, UserId>>>,
    _temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl FabushiHarnessService {
    pub fn initialize(
        config: &ServerConfig,
        db: &crate::db::ServerDatabase,
        fabushi_bots: Arc<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
    ) -> Result<Self, String> {
        let (bootstrap, temp_dir) =
            resolve_harness_bootstrap_with_env(config, |k| std::env::var(k).ok())?;
        Self::initialize_with_bootstrap(config, db, fabushi_bots, bootstrap, temp_dir)
    }

    pub fn initialize_with_bootstrap(
        _config: &ServerConfig,
        db: &crate::db::ServerDatabase,
        fabushi_bots: Arc<gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
        bootstrap: ResolvedHarnessBootstrap,
        temp_dir: Option<Arc<tempfile::TempDir>>,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&bootstrap.data_root).map_err(|e| {
            format!(
                "Failed to create harness data dir '{}': {e}",
                bootstrap.data_root.display()
            )
        })?;
        std::fs::create_dir_all(&bootstrap.workspace_root).map_err(|e| {
            format!(
                "Failed to create harness workspace dir '{}': {e}",
                bootstrap.workspace_root.display()
            )
        })?;

        let state_db_path = bootstrap.data_root.join("fabushi_state.db");
        let (state_db_raw, recovery) =
            FabushiStateDb::open_with_recovery(&state_db_path).map_err(|e| {
                format!(
                    "Failed to initialize FabushiStateDb at '{}': {e}",
                    state_db_path.display()
                )
            })?;
        let state_db = Arc::new(state_db_raw);
        if !recovery.recovered_task_ids.is_empty() || recovery.cleared_in_flight_receipts > 0 {
            tracing::info!(
                recovered_tasks = recovery.recovered_task_ids.len(),
                cleared_receipts = recovery.cleared_in_flight_receipts,
                recovered_job_runs = recovery.recovered_job_runs,
                "FabushiStateDb completed startup crash recovery"
            );
        }

        let memory_service = Arc::new(
            FabushiMemoryService::open(
                bootstrap.data_root.join("memory"),
                Arc::clone(&state_db),
                bootstrap.data_root.join("fabushi_search_cache.db"),
                L1MemoryLimits::default(),
            )
            .map_err(|e| format!("Failed to initialize FabushiMemoryService: {e}"))?,
        );
        let bot_policies = Arc::new(BotPolicyStore::new(Arc::clone(&state_db)));
        let feed_service = Arc::new(FabushiFeedService::new(
            Arc::clone(&state_db),
            Some(Arc::clone(&memory_service)),
        ));
        let _ = fabushi_bots.attach_feed_service_with_driver(Arc::clone(&feed_service), None, None);
        let server_moment_cb = build_server_moment_published_callback(db.clone(), None);
        fabushi_bots.set_moment_published_callback(Some(server_moment_cb));

        let workflows_root = bootstrap.data_root.join("workflows");
        std::fs::create_dir_all(&workflows_root).map_err(|e| {
            format!(
                "Failed to create harness workflows dir '{}': {e}",
                workflows_root.display()
            )
        })?;
        let mut wf_service = FabushiWorkflowService::new(Arc::clone(&state_db), workflows_root)
            .with_default_surface(ExecutionSurface::ServerHeadless)
            .with_secret_resolver(Arc::new(
                VaultWorkflowSecretResolver::open_default_os_keyring(),
            ));
        if let Ok(http) = SafeWorkflowHttpClient::default_client() {
            wf_service = wf_service.with_http_client(Arc::new(http));
        }
        let workflow_service = Arc::new(wf_service);
        let proactive_service = Arc::new(FabushiProactiveService::new(
            Arc::clone(&state_db),
            Arc::clone(workflow_service.scheduler()),
            Arc::clone(&bot_policies),
            Some(Arc::clone(&feed_service)),
            Some(Arc::clone(&memory_service)),
        ));

        // Single source of truth: wire per-bot policy store & shared FabushiWorkflowService into
        // bot host and DB backend. FabushiBotHost::set_workflow_service automatically late-binds
        // WorkflowAiDriver, WorkflowComputerBackend, and ToolExecutor onto workflow_service.
        fabushi_bots.set_bot_policies(Arc::clone(&bot_policies));
        fabushi_bots.set_workflow_service(Arc::clone(&workflow_service));
        fabushi_bots.set_proactive_service(Arc::clone(&proactive_service));
        db.set_workflow_service(Arc::clone(&workflow_service));

        let approvals = Arc::new(ApprovalLedger::new());
        let mcp_hub = Arc::new(FabushiMcpHub::new(Arc::clone(&approvals)));
        let tool_catalog = Arc::new(RwLock::new(build_initial_tool_catalog()));

        let service = Self {
            bootstrap,
            server_db: db.clone(),
            state_db,
            memory_service,
            bot_policies,
            workflow_service,
            workflow_scheduler_started: AtomicBool::new(false),
            feed_service,
            proactive_service,
            feed_proactive_started: AtomicBool::new(false),
            approvals,
            tool_catalog,
            mcp_hub,
            fabushi_bots,
            user_agents: Arc::new(RwLock::new(HashMap::new())),
            user_workspaces: Arc::new(RwLock::new(HashMap::new())),
            webhook_owners: Arc::new(RwLock::new(HashMap::new())),
            _temp_dir: temp_dir,
        };
        service.sync_mcp_servers_from_db(db);
        Ok(service)
    }

    pub fn bootstrap(&self) -> &ResolvedHarnessBootstrap {
        &self.bootstrap
    }
    pub fn data_root(&self) -> &Path {
        &self.bootstrap.data_root
    }
    pub fn workspace_root(&self) -> &Path {
        &self.bootstrap.workspace_root
    }
    pub fn host_id(&self) -> &str {
        &self.bootstrap.host_id
    }
    pub fn allow_loopback_oauth(&self) -> bool {
        self.bootstrap.allow_loopback_oauth
    }
    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }
    pub fn memory_service(&self) -> &Arc<FabushiMemoryService> {
        &self.memory_service
    }
    pub fn bot_policies(&self) -> &Arc<BotPolicyStore> {
        &self.bot_policies
    }
    pub fn workflow_service(&self) -> &Arc<FabushiWorkflowService> {
        &self.workflow_service
    }
    /// Late-binds a [`WorkflowEventSink`] onto the shared server [`FabushiWorkflowService`].
    pub fn set_workflow_event_sink(&self, sink: Arc<dyn WorkflowEventSink>) {
        self.workflow_service.set_event_sink(sink);
    }
    pub fn feed_service(&self) -> &Arc<FabushiFeedService> {
        &self.feed_service
    }
    pub fn proactive_service(&self) -> &Arc<FabushiProactiveService> {
        &self.proactive_service
    }

    /// Synchronizes a renamed or re-styled Bot's authoritative identity across feeds:
    /// - When `owner_user_id` is `Some(owner)` (private user-owned bot), syncs ONLY that owner's
    ///   loaded workspace feed for strict multi-tenant isolation.
    /// - When `owner_user_id` is `None` (official shared bot), syncs the root feed service and
    ///   every currently loaded per-user `FabushiUserWorkspace` feed.
    pub fn sync_bot_identity_across_feeds(
        &self,
        identity: &fabushi_harness::feed::FeedAuthorIdentity,
        claim_unattributed_official: bool,
        owner_user_id: Option<UserId>,
    ) -> usize {
        if let Some(owner) = owner_user_id {
            return self
                .user_workspaces
                .read()
                .get(&owner.0)
                .cloned()
                .and_then(|ws| {
                    ws.feed
                        .sync_author_bot_identity(identity, claim_unattributed_official)
                        .ok()
                })
                .unwrap_or(0);
        }
        let mut updated = self
            .feed_service
            .sync_author_bot_identity(identity, claim_unattributed_official)
            .unwrap_or(0);
        let workspaces: Vec<Arc<FabushiUserWorkspace>> =
            self.user_workspaces.read().values().cloned().collect();
        for ws in workspaces {
            updated += ws
                .feed
                .sync_author_bot_identity(identity, claim_unattributed_official)
                .unwrap_or(0);
        }
        updated
    }

    /// Idempotently starts both the root autonomous editorial feed scheduler and the root
    /// proactive butler scheduler on the shared `FabushiScheduler` (plus the Moment mirror).
    pub fn start_feed_and_proactive_schedulers(&self) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self
            .feed_proactive_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let shared_scheduler = Arc::clone(self.workflow_service.scheduler());
        if let Err(err) = self
            .feed_service
            .start_autonomous_scheduler_on(Arc::clone(&shared_scheduler), &rt)
        {
            tracing::warn!(
                phase = "root_feed_scheduler_startup",
                error = %err,
                "Failed to start root FabushiFeedService autonomous scheduler"
            );
        }
        if let Err(err) = self.proactive_service.start_scheduler() {
            tracing::warn!(
                phase = "root_proactive_scheduler_startup",
                error = %err,
                "Failed to start root FabushiProactiveService scheduler"
            );
        }
        spawn_proactive_moment_mirror_task(
            &rt,
            &self.proactive_service,
            &self.feed_service,
            self.server_db.clone(),
            None,
        );
    }

    /// Routes a live [`WorkflowRuntimeEvent`] through the owner user's isolated
    /// [`FabushiProactiveService`] 4-way gate into Living Moments, audit logs, and events,
    /// mirroring any published butler Moment immediately into `fabushi_moments_posts`.
    pub fn ingest_workflow_event(&self, event: &WorkflowRuntimeEvent) {
        let (owner_user_raw, owner_bot_raw, is_dry_run) = match event {
            WorkflowRuntimeEvent::RunCompleted {
                owner_user_id,
                owner_bot_id,
                report,
                ..
            }
            | WorkflowRuntimeEvent::RunFailed {
                owner_user_id,
                owner_bot_id,
                report,
                ..
            } => (
                owner_user_id.as_deref(),
                owner_bot_id.as_deref(),
                report.dry_run,
            ),
            WorkflowRuntimeEvent::CheckpointRequired {
                owner_user_id,
                owner_bot_id,
                ..
            } => (owner_user_id.as_deref(), owner_bot_id.as_deref(), false),
        };
        if is_dry_run {
            return;
        }

        let resolved_owner = resolve_workflow_event_owner_user_id(
            &self.server_db,
            owner_user_raw,
            owner_bot_raw,
        );

        if let Some(uid) = resolved_owner {
            if let Ok(ws) = self.try_workspace_for_user(uid, "", None) {
                let mut rx = ws.proactive_service.subscribe();
                if let Err(err) = ws.proactive_service.ingest_workflow_event(event) {
                    tracing::warn!(
                        user_id = uid.0,
                        phase = "proactive_workflow_ingest",
                        error = %err,
                        "Failed ingesting workflow event into per-user FabushiProactiveService"
                    );
                    return;
                }
                while let Ok(ev) = rx.try_recv() {
                    if let ProactiveEvent::MomentPublished {
                        commitment_id,
                        post_id,
                        archetype,
                        ..
                    } = ev
                    {
                        if let Ok(Some(post)) = ws.feed.get_post(&post_id) {
                            crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_butler_meta(
                                &self.server_db,
                                Some(uid.0 as i64),
                                Some(ws.feed.as_ref()),
                                &post,
                                Some(archetype.as_str()),
                                commitment_id.as_deref(),
                            );
                        }
                    }
                }
                return;
            }
        }

        if let Err(err) = self.proactive_service.ingest_workflow_event(event) {
            tracing::warn!(
                phase = "proactive_workflow_ingest_root",
                error = %err,
                "Failed ingesting unowned workflow event into root FabushiProactiveService"
            );
        }
    }

    /// Idempotently performs workflow crash recovery and starts the reactive background
    /// `FabushiScheduler` (plus autonomous feed & proactive butler schedulers) when running
    /// inside an active Tokio runtime.
    pub fn start_workflow_scheduler(&self) -> Result<Option<WorkflowBootRecoveryReport>, String> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Ok(None);
        }
        if self
            .workflow_scheduler_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.start_feed_and_proactive_schedulers();
            return Ok(None);
        }
        match self.workflow_service.start_scheduler_background() {
            Ok(report) => {
                tracing::info!(
                    recovered_runs = report.recovered_run_ids.len(),
                    rearmed_sleeps = report.paused_sleep_runs.len(),
                    "FabushiWorkflowService background scheduler started"
                );
                self.start_feed_and_proactive_schedulers();
                Ok(Some(report))
            }
            Err(err) => {
                self.workflow_scheduler_started
                    .store(false, Ordering::SeqCst);
                Err(format!(
                    "Failed to start FabushiWorkflowService background scheduler: {err}"
                ))
            }
        }
    }
    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }
    pub fn tool_catalog(&self) -> &Arc<RwLock<FabushiToolCatalog>> {
        &self.tool_catalog
    }
    pub fn mcp_hub(&self) -> &Arc<FabushiMcpHub> {
        &self.mcp_hub
    }
    pub fn fabushi_bots(&self) -> &Arc<gpui_telegram_agent::fabushi_bot::FabushiBotHost> {
        &self.fabushi_bots
    }
    pub fn user_agents(
        &self,
    ) -> &Arc<RwLock<HashMap<u64, Arc<gpui_telegram_agent::hermes::HermesEngine>>>> {
        &self.user_agents
    }
    pub fn webhook_owners(&self) -> &Arc<RwLock<HashMap<String, UserId>>> {
        &self.webhook_owners
    }

    /// Synchronizes persisted MCP server descriptors & tools from SQLite into [`FabushiMcpHub`]
    /// and [`FabushiToolCatalog`] strictly as `Deferred` tools.
    pub fn sync_mcp_servers_from_db(&self, db: &crate::db::ServerDatabase) -> usize {
        let rows = match db.load_mcp_servers() {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(
                    phase = "harness_sync_mcp",
                    error_code = "mcp_db_load_failed",
                    error = %err,
                    "Failed loading persisted MCP servers from SQLite during harness sync"
                );
                return 0;
            }
        };
        let mut catalog = self.tool_catalog.write();
        let mut added = 0usize;
        for (server_id, name, endpoint, status, tools_val) in rows {
            let transport = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
                "streamable-http"
            } else {
                "stdio"
            };
            let mut descriptor = McpServerDescriptor::new(&server_id, &name, transport, &status);
            if !endpoint.trim().is_empty() {
                descriptor.endpoint = Some(endpoint);
            }
            let mut registered_tools = Vec::new();
            match serde_json::from_value::<Vec<gpui_telegram_agent::McpToolDefinition>>(tools_val) {
                Ok(defs) => {
                    for def in defs {
                        let schema: Value = match serde_json::from_str(&def.input_schema_json) {
                            Ok(v) => v,
                            Err(err) => {
                                tracing::warn!(
                                    server_id = %server_id,
                                    tool = %def.name,
                                    phase = "harness_sync_mcp",
                                    error_code = "mcp_tool_schema_invalid_json",
                                    error = %err,
                                    "Persisted MCP tool input_schema_json failed to parse; using empty object schema"
                                );
                                serde_json::json!({ "type": "object" })
                            }
                        };
                        registered_tools.push(McpRegisteredTool::new(
                            def.name,
                            &server_id,
                            compact_summary(&def.description),
                            def.description,
                            schema,
                            map_agent_risk_level(def.risk_level),
                        ));
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        server_id = %server_id,
                        phase = "harness_sync_mcp",
                        error_code = "mcp_tools_payload_invalid",
                        error = %err,
                        "Skipped unparseable persisted MCP tool definitions for server"
                    );
                }
            }
            match self.mcp_hub.register_server_into_catalog(
                descriptor,
                registered_tools,
                &mut catalog,
            ) {
                Ok(count) => added += count,
                Err(err) => {
                    tracing::warn!(
                        server_id = %server_id,
                        phase = "harness_sync_mcp",
                        error_code = err.error_code(),
                        error = %err,
                        "Failed registering persisted MCP server into unified catalog"
                    );
                }
            }
        }
        added
    }

    /// Returns the isolated per-user workspace root directory under `fabushi_agents/users/<user_id>/core/workspace`
    /// (falling back to `<bootstrap.workspace_root>/users/<user_id>/core/workspace` in ephemeral mode).
    pub fn user_workspace_root(&self, user_id: UserId) -> PathBuf {
        if let Some(ref agents_users) = self.bootstrap.agent_users_root {
            agents_users
                .join(user_id.0.to_string())
                .join("core")
                .join("workspace")
        } else {
            self.bootstrap
                .workspace_root
                .join("users")
                .join(user_id.0.to_string())
                .join("core")
                .join("workspace")
        }
    }

    fn sync_host_bridges_to_user_agent(&self, engine: &gpui_telegram_agent::hermes::HermesEngine) {
        let core = self.fabushi_bots.core_engine();
        if engine.platform_im_bridge().is_none() {
            if let Some(bridge) = core.platform_im_bridge() {
                engine.set_platform_im_bridge(bridge);
            }
        }
        if engine.group_workspace_bridge().is_none() {
            if let Some(ws) = core.group_workspace_bridge() {
                engine.set_group_workspace_bridge(ws);
            }
        }
        if engine.teammate_handler().is_none() {
            if let Some(handler) = core.teammate_handler() {
                engine.set_teammate_handler(handler);
            }
        }
        if engine.miniapp_studio_bridge().is_none() {
            if let Some(bridge) = self.fabushi_bots.miniapp_studio_bridge() {
                engine.set_miniapp_studio_bridge(bridge);
            }
        }
    }

    /// Returns a strictly account-isolated core agent instance for `user_id`, failing cleanly with
    /// HTTP 503 instead of panicking or silently falling back to an ephemeral in-memory core.
    pub fn try_agent_for_user(
        &self,
        user_id: UserId,
        default_model: &str,
        computers: Arc<crate::routes::computers::ComputerControlService>,
        db: Arc<crate::db::ServerDatabase>,
        permission_dock: Arc<gpui_telegram_agent::ToolPermissionDock>,
        mcp_registry: Arc<std::sync::RwLock<gpui_telegram_agent::McpRegistry>>,
    ) -> Result<Arc<gpui_telegram_agent::hermes::HermesEngine>, Response> {
        const MAX_CACHED_USER_AGENTS: usize = 256;
        if let Some(existing) = self.user_agents.read().get(&user_id.0) {
            self.sync_host_bridges_to_user_agent(existing);
            return Ok(Arc::clone(existing));
        }

        let workspace_root = self.user_workspace_root(user_id);
        std::fs::create_dir_all(&workspace_root).map_err(|e| {
            crate::routes::err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "agent_core_unavailable",
                &format!(
                    "Failed to prepare isolated workspace for user {}: {e}",
                    user_id.0
                ),
            )
        })?;
        let data_dir = match self.bootstrap.agent_users_root.as_ref() {
            Some(root) => {
                let canonical_dir = root.join(user_id.0.to_string()).join("core");
                let legacy_dir = root.join(format!("user_{}", user_id.0)).join("core");
                let dir = if !canonical_dir.join("hermes_state.db").exists()
                    && legacy_dir.join("hermes_state.db").exists()
                {
                    legacy_dir
                } else {
                    canonical_dir
                };
                std::fs::create_dir_all(&dir).map_err(|e| {
                    crate::routes::err_resp(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "agent_core_unavailable",
                        &format!(
                            "Failed to prepare agent data dir for user {}: {e}",
                            user_id.0
                        ),
                    )
                })?;
                Some(dir)
            }
            None => None,
        };
        let cfg = gpui_telegram_agent::hermes::HermesEngineConfig {
            workspace_root,
            data_dir,
            default_model: default_model.to_string(),
            ..Default::default()
        };
        let created = gpui_telegram_agent::hermes::HermesEngine::new(cfg).map_err(|e| {
            tracing::error!(user_id = user_id.0, error = %e, "Failed to initialize user-isolated Fabushi agent core");
            crate::routes::err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "agent_core_unavailable",
                &format!("Failed to initialize user-isolated agent core: {e}"),
            )
        })?;
        let engine = Arc::new(created);
        engine.providers().set_multi_tenant_server_mode(true);
        engine.set_bound_agent_id(format!("user_{}_core", user_id.0));
        engine.set_computer_provider(computers);
        let moment_cb_db = (*db).clone();
        engine.set_agentic_backend(db);
        engine.set_workflow_service(Arc::clone(&self.workflow_service));
        engine.set_permission_dock(permission_dock);
        engine.set_shared_mcp_registry(mcp_registry);
        self.sync_host_bridges_to_user_agent(&engine);
        let owner_feed_opt = if let Ok(ws) = self.try_workspace_for_user(user_id, "", None) {
            engine.set_feed_service(Arc::clone(&ws.feed));
            engine.set_proactive_service(Arc::clone(&ws.proactive_service));
            if !ws.feed.has_driver() {
                ws.feed.set_driver(
                    gpui_telegram_agent::FabushiFeedDriverImpl::new(Arc::clone(&engine))
                        .with_user_id(user_id.0.to_string())
                        .with_workflow_service(Arc::clone(&self.workflow_service))
                        .with_scheduler(Arc::clone(self.workflow_service.scheduler()))
                        .into_arc(),
                );
            }
            Some(Arc::clone(&ws.feed))
        } else {
            None
        };
        engine.set_moment_published_callback(Some(build_server_moment_published_callback_with_feed(
            moment_cb_db,
            Some(user_id.0 as i64),
            owner_feed_opt,
        )));

        let mut guard = self.user_agents.write();
        if let Some(existing) = guard.get(&user_id.0) {
            return Ok(Arc::clone(existing));
        }
        if guard.len() >= MAX_CACHED_USER_AGENTS {
            if let Some(evict_key) = guard
                .iter()
                .find(|(_, v)| Arc::strong_count(v) == 1)
                .map(|(k, _)| *k)
                .or_else(|| guard.keys().next().copied())
            {
                guard.remove(&evict_key);
            }
        }
        guard.insert(user_id.0, Arc::clone(&engine));
        Ok(engine)
    }

    /// Ensures a resolved per-`(user_id, bot_id)` server [`HermesEngine`] is wired to the
    /// owner user's isolated per-user [`FabushiFeedService`] and user-scoped moment callback,
    /// rather than falling back to the shared global feed service.
    pub fn attach_user_feed_service_to_engine(
        &self,
        engine: &Arc<gpui_telegram_agent::hermes::HermesEngine>,
        user_id: UserId,
        public_base_url: &str,
        db: &crate::db::ServerDatabase,
    ) {
        if user_id.0 == 0 {
            return;
        }
        let owner_feed_opt =
            if let Ok(ws) = self.try_workspace_for_user(user_id, public_base_url, None) {
                engine.set_feed_service(Arc::clone(&ws.feed));
                engine.set_proactive_service(Arc::clone(&ws.proactive_service));
                if !ws.feed.has_driver() {
                    ws.feed.set_driver(
                        gpui_telegram_agent::FabushiFeedDriverImpl::new(Arc::clone(engine))
                            .with_user_id(user_id.0.to_string())
                            .with_workflow_service(Arc::clone(&self.workflow_service))
                            .with_scheduler(Arc::clone(self.workflow_service.scheduler()))
                            .into_arc(),
                    );
                }
                Some(Arc::clone(&ws.feed))
            } else {
                None
            };
        engine.set_moment_published_callback(Some(build_server_moment_published_callback_with_feed(
            db.clone(),
            Some(user_id.0 as i64),
            owner_feed_opt,
        )));
    }

    /// Returns a strictly account-isolated [`FabushiUserWorkspace`] backed by one per-user
    /// `FabushiStateDb` + `FabushiMemoryService` + `FabushiServerOps` + `FabushiFeedService`
    /// + `FabushiProactiveService`, returning HTTP 500 on initialization failure instead of
    /// panicking or falling back to shared state.
    pub fn try_workspace_for_user(
        &self,
        user_id: UserId,
        public_base_url: &str,
        workspace_root_override: Option<&Path>,
    ) -> Result<Arc<FabushiUserWorkspace>, Response> {
        const MAX_CACHED_USER_WORKSPACES: usize = 128;
        if let Some(existing) = self.user_workspaces.read().get(&user_id.0).cloned() {
            existing.ensure_schedulers_started(&self.server_db);
            return Ok(existing);
        }

        let base_root = workspace_root_override.unwrap_or(&self.bootstrap.workspace_root);
        let user_root = base_root.join("users").join(format!("u_{}", user_id.0));
        std::fs::create_dir_all(&user_root)
            .map_err(|e| workspace_init_err(user_id, "workspace directory", &e))?;

        let state_db = Arc::new(
            FabushiStateDb::open(&user_root.join("fabushi_workspace.db"))
                .map_err(|e| workspace_init_err(user_id, "state db", &e))?,
        );
        let policy_store = Arc::new(BotPolicyStore::new(Arc::clone(&state_db)));
        let scheduler = Arc::new(FabushiScheduler::new(
            Arc::clone(&state_db),
            SchedulerConfig::default(),
        ));
        let memory = Arc::new(
            FabushiMemoryService::open(
                user_root.join("memory"),
                Arc::clone(&state_db),
                user_root.join("memory_search.db"),
                L1MemoryLimits::default(),
            )
            .map_err(|e| workspace_init_err(user_id, "memory service", &e))?,
        );
        let feed = Arc::new(FabushiFeedService::new(
            Arc::clone(&state_db),
            Some(Arc::clone(&memory)),
        ));
        let proactive_service = Arc::new(
            FabushiProactiveService::new(
                Arc::clone(&state_db),
                Arc::clone(&scheduler),
                Arc::clone(&policy_store),
                Some(Arc::clone(&feed)),
                Some(Arc::clone(&memory)),
            )
            .with_turn_executor(Arc::new(
                gpui_telegram_agent::AgentProactiveTurnExecutor::new(Arc::clone(
                    &self.fabushi_bots,
                ))
                .with_user_id(user_id.0.to_string()),
            )),
        );
        if let Some(engine) = self.user_agents.read().get(&user_id.0).cloned() {
            engine.set_feed_service(Arc::clone(&feed));
            engine.set_proactive_service(Arc::clone(&proactive_service));
            feed.set_driver(
                gpui_telegram_agent::FabushiFeedDriverImpl::new(engine)
                    .with_user_id(user_id.0.to_string())
                    .with_workflow_service(Arc::clone(&self.workflow_service))
                    .with_scheduler(Arc::clone(&scheduler))
                    .into_arc(),
            );
        }
        let ops = Arc::new(FabushiServerOps::new(
            Arc::clone(&state_db),
            Arc::clone(&memory),
            user_root.join("worktrees"),
        ));
        let ws = Arc::new(FabushiUserWorkspace {
            user_id,
            data_dir: user_root,
            webhook_base_url: public_base_url.to_string(),
            state_db,
            policy_store,
            scheduler,
            memory,
            ops,
            feed,
            proactive_service,
            im_links: Arc::new(RwLock::new(HashMap::new())),
            schedulers_started: AtomicBool::new(false),
        });

        let evicted = {
            let mut guard = self.user_workspaces.write();
            if let Some(existing) = guard.get(&user_id.0).cloned() {
                drop(guard);
                existing.ensure_schedulers_started(&self.server_db);
                return Ok(existing);
            }
            let evicted = if guard.len() >= MAX_CACHED_USER_WORKSPACES {
                guard
                    .iter()
                    .find(|(_, v)| Arc::strong_count(v) == 1)
                    .map(|(k, _)| *k)
                    .or_else(|| guard.keys().next().copied())
                    .and_then(|evict_key| guard.remove(&evict_key))
            } else {
                None
            };
            guard.insert(user_id.0, Arc::clone(&ws));
            evicted
        };
        if let Some(old_ws) = evicted {
            old_ws.proactive_service.set_turn_executor(None);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    old_ws.scheduler.stop().await;
                });
            }
        }
        ws.ensure_schedulers_started(&self.server_db);
        Ok(ws)
    }

    pub fn register_webhook_owner(&self, hook_id: impl Into<String>, user_id: UserId) {
        self.webhook_owners.write().insert(hook_id.into(), user_id);
    }

    pub fn resolve_workspace_for_webhook(
        &self,
        hook_id: &str,
        opt_user_id: Option<UserId>,
        public_base_url: &str,
        workspace_root_override: Option<&Path>,
    ) -> Option<Arc<FabushiUserWorkspace>> {
        if let Some(owner) = self.webhook_owners.read().get(hook_id).copied() {
            return self
                .try_workspace_for_user(owner, public_base_url, workspace_root_override)
                .ok();
        }
        if let Some(uid) = opt_user_id {
            return self
                .try_workspace_for_user(uid, public_base_url, workspace_root_override)
                .ok();
        }
        let workspaces: Vec<Arc<FabushiUserWorkspace>> =
            self.user_workspaces.read().values().cloned().collect();
        for ws in workspaces {
            if ws
                .ops
                .bots()
                .list_webhooks()
                .ok()
                .is_some_and(|list| list.iter().any(|w| w.id == hook_id))
            {
                self.register_webhook_owner(hook_id.to_string(), ws.user_id);
                return Some(ws);
            }
        }
        None
    }

    pub async fn sync_startup(&self) -> Result<(), String> {
        let _ = self.start_workflow_scheduler()?;
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<(), String> {
        let workspaces: Vec<Arc<FabushiUserWorkspace>> = self
            .user_workspaces
            .write()
            .drain()
            .map(|(_, ws)| ws)
            .collect();
        for ws in workspaces {
            ws.proactive_service.set_turn_executor(None);
            ws.scheduler.stop().await;
        }
        self.proactive_service.set_turn_executor(None);
        self.workflow_service.shutdown().await;
        self.workflow_scheduler_started
            .store(false, Ordering::SeqCst);
        self.feed_proactive_started.store(false, Ordering::SeqCst);
        self.mcp_hub.shutdown().await;
        self.user_agents.write().clear();
        Ok(())
    }

    pub fn health_dto(&self) -> FabushiHarnessHealthDto {
        let schema_version = self.state_db.schema_version();
        let journal_mode = self.state_db.journal_mode();
        let state_db_ok = schema_version.is_ok() && journal_mode.is_ok();
        let memory_service_ok = self.memory_service.capture_frozen_snapshot().is_ok();
        let recovery = self.state_db.startup_recovery();

        let servers = self.mcp_hub.registry().list_servers();
        let unhealthy = servers
            .iter()
            .filter(|s| s.health != McpServerHealth::Healthy)
            .count();

        FabushiHarnessHealthDto {
            healthy: state_db_ok && memory_service_ok,
            brand: BRAND_NAME.to_string(),
            engine: "fabushi-harness".to_string(),
            canonical_api_prefix: FABUSHI_CANONICAL_API_PREFIX.to_string(),
            deprecated_prefixes: FABUSHI_DEPRECATED_API_PREFIXES
                .iter()
                .map(|p| (*p).to_string())
                .collect(),
            state_db_ok,
            state_db_schema_version: schema_version.unwrap_or(0),
            state_db_journal_mode: journal_mode.unwrap_or_else(|_| "unknown".to_string()),
            memory_service_ok,
            recovered_tasks_on_startup: recovery.recovered_task_ids.len(),
            cleared_in_flight_receipts_on_startup: recovery.cleared_in_flight_receipts,
            mcp_healthy_servers: servers.len().saturating_sub(unhealthy),
            mcp_unhealthy_servers: unhealthy,
            active_user_agents: self.user_agents.read().len(),
            active_user_workspaces: self.user_workspaces.read().len(),
        }
    }

    pub fn tool_summary_dto(&self) -> FabushiHarnessToolSummaryDto {
        let payload = self
            .tool_catalog
            .read()
            .build_prompt_payload(&[], &HashSet::new());
        let servers = self.mcp_hub.registry().list_servers();
        let mcp_unhealthy = servers
            .iter()
            .filter(|s| s.health != McpServerHealth::Healthy)
            .count();
        FabushiHarnessToolSummaryDto {
            total_registered: payload.total_registered,
            direct_schema_count: payload.injected_schema_count,
            deferred_directory_count: payload.deferred_count,
            mcp_servers_total: servers.len(),
            mcp_healthy_servers: servers.len().saturating_sub(mcp_unhealthy),
            mcp_unhealthy_servers: mcp_unhealthy,
            mcp_tools_total: self.mcp_hub.registry().list_tools().len(),
        }
    }

    pub fn tool_catalog_response(
        &self,
        query: Option<&str>,
        limit: usize,
    ) -> FabushiHarnessToolCatalogResponse {
        let catalog = self.tool_catalog.read();
        let payload = catalog.build_prompt_payload(&[], &HashSet::new());
        let direct_tools = payload
            .direct_schemas
            .iter()
            .map(|s| s.name.clone())
            .collect();
        let deferred_tools = payload
            .deferred_directory
            .iter()
            .map(|d| d.name.clone())
            .collect();
        let search_hits = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => catalog
                .search(q, limit.clamp(1, 50))
                .into_iter()
                .map(|hit| FabushiHarnessToolHitDto {
                    name: hit.name,
                    short_summary: hit.short_summary,
                    source: hit.source.label(),
                    tier: match hit.tier {
                        ToolExposureTier::DirectCore => "direct_core".to_string(),
                        ToolExposureTier::DirectScene { scene } => format!("direct_scene:{scene}"),
                        ToolExposureTier::Deferred => "deferred".to_string(),
                    },
                    score: hit.score,
                })
                .collect(),
            None => Vec::new(),
        };
        drop(catalog);

        FabushiHarnessToolCatalogResponse {
            summary: self.tool_summary_dto(),
            direct_tools,
            deferred_tools,
            search_hits,
        }
    }

    pub fn overview_dto(&self, pending_approvals: usize) -> FabushiHarnessOverviewDto {
        let primary_config_dir = self
            .bootstrap
            .brand_paths
            .as_ref()
            .map(|p| p.primary_config_dir().display().to_string())
            .unwrap_or_else(|| "~/.fabushi".to_string());
        let legacy_config_dirs_detected = self
            .bootstrap
            .brand_paths
            .as_ref()
            .map(|p| {
                p.discover_existing_legacy_dirs()
                    .into_iter()
                    .map(|entry| match entry.source {
                        PathSource::Legacy(label) => label,
                        PathSource::Primary => entry.path.display().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let deprecated_routes = FABUSHI_DEPRECATED_API_PREFIXES
            .iter()
            .map(|prefix| FabushiDeprecatedPrefixDto {
                legacy_prefix: (*prefix).to_string(),
                canonical_prefix: FABUSHI_CANONICAL_API_PREFIX.to_string(),
                deprecated: true,
            })
            .collect();

        FabushiHarnessOverviewDto {
            health: self.health_dto(),
            brand_paths: FabushiHarnessBrandPathsDto {
                brand_name: BRAND_NAME.to_string(),
                primary_config_dir,
                data_root: self.bootstrap.data_root.display().to_string(),
                primary_env_prefix: PRIMARY_ENV_PREFIX.to_string(),
                legacy_config_dirs_detected,
                env_sources: self.bootstrap.env_sources.clone(),
            },
            tools: self.tool_summary_dto(),
            approvals: FabushiHarnessApprovalSummaryDto {
                pending_approvals,
                single_use_policy_enforced: true,
                shell_prefix_generalization_blocked: true,
                untrusted_arg_stripping_enabled: true,
            },
            host_id: self.bootstrap.host_id.clone(),
            capabilities: [
                "fabushi_harness",
                "progressive_tool_catalog",
                "unified_mcp_hub",
                "three_tier_memory",
                "single_use_approvals",
                "isolated_worktrees",
                "durable_workflows",
                "reactive_scheduler",
                "unified_rpc_v3",
                "personal_editorial_feed",
                "social_moments",
                "proactive_butler",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            deprecated_routes,
        }
    }
}

fn parse_workflow_owner_uid_str(raw: &str) -> Option<UserId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = trimmed.strip_prefix("user_").unwrap_or(trimmed);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let after = &rest[digits.len()..];
    if after.is_empty() || after.starts_with('_') || after.starts_with(':') {
        digits.parse::<u64>().ok().filter(|&id| id > 0).map(UserId)
    } else {
        None
    }
}

fn resolve_workflow_event_owner_user_id(
    db: &crate::db::ServerDatabase,
    owner_user_id: Option<&str>,
    owner_bot_id: Option<&str>,
) -> Option<UserId> {
    if let Some(uid) = owner_user_id.and_then(parse_workflow_owner_uid_str) {
        return Some(uid);
    }
    if let Some(raw_bot) = owner_bot_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(uid) = parse_workflow_owner_uid_str(raw_bot) {
            return Some(uid);
        }
        if let Some(pos) = raw_bot.find(":user_") {
            if let Some(uid) = parse_workflow_owner_uid_str(&raw_bot[pos + 1..]) {
                return Some(uid);
            }
        }
        let base = raw_bot.split(':').next().unwrap_or(raw_bot);
        let digits = base.strip_prefix("bot:").unwrap_or(base);
        if let Ok(bot_i64) = digits.parse::<i64>() {
            if bot_i64 > 0 {
                if let Ok(Some(bot_rec)) = db.get_bot_by_user_id(bot_i64) {
                    if !bot_rec.is_official && bot_rec.owner_user_id > 0 {
                        return Some(UserId(bot_rec.owner_user_id as u64));
                    }
                }
            }
        }
    }
    None
}

/// Builds a server-side callback for `HermesEngine::set_moment_published_callback` that
/// idempotently mirrors published `fabushi_harness::FeedPost` items into V62 `fabushi_moments_posts`.
pub fn build_server_moment_published_callback(
    db: crate::db::ServerDatabase,
    fallback_owner_user_id: Option<i64>,
) -> Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync> {
    build_server_moment_published_callback_with_feed(db, fallback_owner_user_id, None)
}

/// Variant of [`build_server_moment_published_callback`] that passes the owner user's
/// [`FabushiFeedService`] so server callback gating evaluates against the owner's warm profile.
pub fn build_server_moment_published_callback_with_feed(
    db: crate::db::ServerDatabase,
    fallback_owner_user_id: Option<i64>,
    owner_feed: Option<Arc<FabushiFeedService>>,
) -> Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync> {
    Arc::new(move |post: fabushi_harness::FeedPost| {
        crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_feed(
            &db,
            fallback_owner_user_id,
            owner_feed.as_deref(),
            &post,
        );
    })
}

fn workspace_init_err(user_id: UserId, stage: &str, err: &dyn std::fmt::Display) -> Response {
    tracing::error!(
        user_id = user_id.0,
        stage,
        phase = "harness_workspace_init",
        error_code = "harness_workspace_init_failed",
        error = %err,
        "Failed to initialize user Fabushi workspace"
    );
    crate::routes::err_resp_with_hint(
        StatusCode::INTERNAL_SERVER_ERROR,
        "harness_workspace_init_failed",
        &format!("Failed to initialize user Fabushi workspace ({stage}): {err}"),
        "Check disk space and write permissions under FABUSHI_DATA_DIR and inspect logs by `x-request-id`.",
    )
}

fn build_initial_tool_catalog() -> FabushiToolCatalog {
    let mut catalog = FabushiToolCatalog::new();
    for spec in all_builtin_tool_specs() {
        let tier = if DIRECT_CORE_TOOL_NAMES.contains(&spec.name.as_str()) {
            ToolExposureTier::DirectCore
        } else if spec.toolset == ToolsetId::Browser {
            ToolExposureTier::DirectScene {
                scene: "browser".to_string(),
            }
        } else if gpui_telegram_agent::is_personal_feed_tool(&spec.name)
            || fabushi_harness::is_moment_tool(&spec.name)
        {
            ToolExposureTier::DirectScene {
                scene: "personal_feed".to_string(),
            }
        } else if fabushi_harness::is_scene_tool(&spec.name) {
            ToolExposureTier::DirectScene {
                scene: fabushi_harness::SCENE_TOOL_SCENE_NAME.to_string(),
            }
        } else {
            ToolExposureTier::Deferred
        };
        let _ = catalog.register(ToolDefinition {
            name: spec.name,
            short_summary: compact_summary(&spec.description),
            description: spec.description,
            parameters_schema: spec.parameters_schema,
            tags: vec![spec.toolset.as_str().to_string()],
            tier,
            source: ToolSource::Builtin,
            concurrency_safe: spec.read_only && spec.parallel_safe,
        });
    }
    let _ = fabushi_harness::register_moment_tools_into_catalog(&mut catalog);
    let _ = fabushi_harness::register_scene_tools_into_catalog(&mut catalog);
    let _ = register_proactive_tools_into_catalog(&mut catalog);
    catalog
}

fn compact_summary(desc: &str) -> String {
    let first_line = desc.lines().next().unwrap_or(desc).trim();
    if first_line.chars().count() <= 120 {
        first_line.to_string()
    } else {
        let truncated: String = first_line.chars().take(117).collect();
        format!("{truncated}...")
    }
}

fn map_agent_risk_level(level: gpui_telegram_agent::ToolRiskLevel) -> McpToolRiskLevel {
    match level {
        gpui_telegram_agent::ToolRiskLevel::ReadOnly => McpToolRiskLevel::ReadOnly,
        gpui_telegram_agent::ToolRiskLevel::Low => McpToolRiskLevel::Low,
        gpui_telegram_agent::ToolRiskLevel::Medium => McpToolRiskLevel::Medium,
        gpui_telegram_agent::ToolRiskLevel::High => McpToolRiskLevel::High,
        gpui_telegram_agent::ToolRiskLevel::CriticalDestructive => {
            McpToolRiskLevel::CriticalDestructive
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_prioritizes_fabushi_env_and_falls_back_read_only_to_legacy() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_env_")
            .tempdir()
            .expect("tempdir");
        let primary_dir = td.path().join("fabushi_data").display().to_string();
        let legacy_dir = td.path().join("legacy_orca").display().to_string();
        let prio_env = HashMap::from([
            ("HOME", td.path().display().to_string()),
            ("FABUSHI_DATA_DIR", primary_dir.clone()),
            ("ORCA_DATA_DIR", legacy_dir.clone()),
            ("FABUSHI_HOST_ID", "fabushi-prod-1".to_string()),
            ("ORCA_HOST_ID", "legacy-orca-host".to_string()),
            ("FABUSHI_ALLOW_LOOPBACK_OAUTH", "1".to_string()),
        ]);
        let (boot, _) = resolve_harness_bootstrap_with_env(&ServerConfig::default(), |k| {
            prio_env.get(k).cloned()
        })
        .unwrap();
        assert_eq!(boot.data_root, PathBuf::from(&primary_dir));
        assert_eq!(boot.host_id, "fabushi-prod-1");
        assert!(boot.allow_loopback_oauth);
        assert_eq!(
            boot.env_sources.get("DATA_DIR").map(String::as_str),
            Some("FABUSHI_DATA_DIR")
        );
        assert_eq!(
            boot.brand_paths.as_ref().unwrap().primary_config_dir(),
            td.path().join(".fabushi")
        );

        let legacy_env = HashMap::from([
            ("HOME", td.path().display().to_string()),
            ("ORCA_DATA_DIR", legacy_dir.clone()),
            ("ORCA_HOST_ID", "legacy-host-9".to_string()),
            ("ORCA_ALLOW_LOOPBACK_OAUTH", "1".to_string()),
        ]);
        let (legacy_boot, _) = resolve_harness_bootstrap_with_env(&ServerConfig::default(), |k| {
            legacy_env.get(k).cloned()
        })
        .unwrap();
        assert_eq!(legacy_boot.data_root, PathBuf::from(&legacy_dir));
        assert_eq!(legacy_boot.host_id, "legacy-host-9");
        assert!(legacy_boot.allow_loopback_oauth);
        assert_eq!(
            legacy_boot.env_sources.get("DATA_DIR").map(String::as_str),
            Some("ORCA_DATA_DIR")
        );
    }

    #[test]
    fn harness_service_initializes_state_db_catalog_and_user_isolation() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_harness_svc_")
            .tempdir()
            .expect("tempdir");
        let env_map: HashMap<&str, String> = HashMap::from([
            ("HOME", td.path().display().to_string()),
            (
                "FABUSHI_DATA_DIR",
                td.path().join("harness_data").display().to_string(),
            ),
            ("FABUSHI_HOST_ID", "unit-test-host".to_string()),
        ]);

        let cfg = ServerConfig::default();
        let db = crate::db::ServerDatabase::open_in_memory().expect("in-memory db");
        let bots = Arc::new(
            gpui_telegram_agent::fabushi_bot::FabushiBotHost::new_unified_ephemeral(
                &cfg.default_agent_model,
            )
            .expect("ephemeral bot host"),
        );
        let (boot, tmp) =
            resolve_harness_bootstrap_with_env(&cfg, |k| env_map.get(k).cloned()).expect("boot");
        let svc = FabushiHarnessService::initialize_with_bootstrap(&cfg, &db, bots, boot, tmp)
            .expect("init harness service");

        assert!(svc.fabushi_bots().bot_policies().is_some());
        assert!(svc.workflow_service().has_ai_driver());
        assert!(svc.workflow_service().has_computer_backend());
        assert!(svc.workflow_service().has_tool_executor());

        let health = svc.health_dto();
        assert!(health.healthy);
        assert_eq!(health.brand, "Fabushi");
        assert_eq!(health.canonical_api_prefix, "/api/v1/fabushi");
        assert!(health.state_db_ok);
        assert_eq!(
            health.state_db_schema_version,
            fabushi_harness::CURRENT_SCHEMA_VERSION
        );
        assert!(health.memory_service_ok);

        let catalog_resp = svc.tool_catalog_response(Some("terminal"), 5);
        assert!(catalog_resp.summary.total_registered > catalog_resp.summary.direct_schema_count);
        assert!(catalog_resp.summary.deferred_directory_count > 0);
        assert!(!catalog_resp.search_hits.is_empty());
        assert!(
            catalog_resp
                .direct_tools
                .iter()
                .any(|name| name == "fabushi_moment_publish")
        );

        let u1 = svc
            .try_workspace_for_user(UserId(1001), "https://connect.example.com", None)
            .expect("user 1001 workspace");
        let u2 = svc
            .try_workspace_for_user(UserId(1002), "https://connect.example.com", None)
            .expect("user 1002 workspace");
        assert_ne!(u1.data_dir, u2.data_dir);
        assert_eq!(svc.health_dto().active_user_workspaces, 2);

        // Verify server moment callback rejects low-value operational plumbing trivia via Value Gate
        // and mirrors high-value BotAutonomous FeedPost into V62 moments store with tenant isolation.
        let cb = build_server_moment_published_callback(db.clone(), Some(1001));
        cb(fabushi_harness::FeedPost {
            id: "fpost_srv_cb_plumbing".to_string(),
            title: "启动超时，先查状态再重试".to_string(),
            body: "我启动小程序时遇到30s超时，先查状态发现循环已发送15/250，不要盲目重试。"
                .to_string(),
            author_id: Some("bot:600042".to_string()),
            author_name: "OpsBot".to_string(),
            author_kind: fabushi_harness::FeedAuthorKind::Bot,
            author_bot_id: Some(600_042),
            tags: vec!["timeout".to_string(), "miniapp".to_string()],
            moment_origin: fabushi_harness::FeedPostOrigin::BotAutonomous,
            created_at_ms: 1_700_000_005_000,
            updated_at_ms: 1_700_000_005_000,
            ..Default::default()
        });
        assert!(
            db.get_moment_post_by_id("fpost_srv_cb_plumbing", Some(1001))
                .unwrap()
                .is_none(),
            "operational plumbing BotAutonomous moment must be rejected by server callback gate"
        );

        cb(fabushi_harness::FeedPost {
            id: "fpost_srv_cb_1".to_string(),
            title: "SQLite WAL Batch Hydration Architecture for Low-Latency Desktop Feeds"
                .to_string(),
            body: "Batching SQLite WAL queries eliminates N+1 roundtrips across local and server timelines.\n\n\
                   1. Root Cause: Issuing per-row secondary queries under a shared mutex stalls concurrent readers by 180ms at p99.\n\
                   2. Verified Design: Grouping 400 IDs per `WHERE id IN (...)` batch reduced p99 hydration latency from 210ms to 14ms in benchmarks.\n\
                   3. Actionable Takeaway: Prefer indexed `IN` chunking + explicit column projections whenever hydrating multi-actor social timelines."
                .to_string(),
            author_id: Some("bot:600042".to_string()),
            author_name: "OpsBot".to_string(),
            author_kind: fabushi_harness::FeedAuthorKind::Bot,
            author_bot_id: Some(600_042),
            tags: vec!["sqlite".to_string(), "architecture".to_string()],
            moment_origin: fabushi_harness::FeedPostOrigin::BotAutonomous,
            created_at_ms: 1_700_000_010_000,
            updated_at_ms: 1_700_000_010_000,
            ..Default::default()
        });
        // Owner user 1001 sees their bot's autonomous insight; unrelated user 1002 does NOT.
        let listed_owner = db
            .list_moments(&crate::db::moments_store::ServerMomentListQuery {
                viewer_user_id: 1001,
                author_id: None,
                author_bot_id: Some(600_042),
                limit: 10,
                ..Default::default()
            })
            .expect("list persisted bot moment for owner");
        assert_eq!(listed_owner.posts.len(), 1);
        assert_eq!(listed_owner.posts[0].id, "fpost_srv_cb_1");

        let listed_other = db
            .list_moments(&crate::db::moments_store::ServerMomentListQuery {
                viewer_user_id: 1002,
                author_id: None,
                author_bot_id: Some(600_042),
                limit: 10,
                ..Default::default()
            })
            .expect("list persisted bot moment for unrelated viewer");
        assert!(
            listed_other.posts.is_empty(),
            "unrelated user 1002 must not see user 1001's private BotAutonomous insight"
        );

        // Verify per-user FabushiProactiveService isolation on FabushiUserWorkspace.
        let cmt = u1
            .proactive_service
            .create_commitment(fabushi_harness::CreateCommitmentInput {
                bot_id: "777000".to_string(),
                title: "Verify release pipeline".to_string(),
                goal: "Check release build completion".to_string(),
                ..Default::default()
            })
            .expect("create proactive commitment on u1");
        assert_eq!(
            u1.proactive_service
                .list_commitments(Some("777000"), false, 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            u2.proactive_service
                .list_commitments(Some("777000"), false, 10)
                .unwrap()
                .is_empty(),
            "user 1002 workspace must not see user 1001's proactive commitment {}",
            cmt.id
        );

        // Verify warm-profile callback evaluates against owner's live UserInterestProfile
        // (e.g. muted topic in u1.feed blocks server persistence via callback!).
        let _ = u1.feed.ingest_profile_signals(&[fabushi_harness::UserContentSignal {
            kind: fabushi_harness::UserContentSignalKind::MuteTopic,
            post_id: None,
            author_id: None,
            archetype: None,
            text: "muted_quantum_promo".to_string(),
            topics: vec!["muted_quantum_promo".to_string()],
            weight_override: None,
            is_autonomous_post: false,
            occurred_at_ms: chrono::Utc::now().timestamp_millis(),
        }]);
        let warm_cb = build_server_moment_published_callback_with_feed(
            db.clone(),
            Some(1001),
            Some(Arc::clone(&u1.feed)),
        );
        warm_cb(fabushi_harness::FeedPost {
            id: "fpost_srv_cb_muted".to_string(),
            title: "Deep Architecture Note on Muted Quantum Promo Pipelines".to_string(),
            body: "Detailed architectural review covering muted_quantum_promo throughput benchmarks.\n\n\
                   1. Root Cause: High fanout across muted_quantum_promo workers saturated queues.\n\
                   2. Verified Design: Sharding partitions reduced p99 latency from 190ms to 15ms.\n\
                   3. Actionable Takeaway: Apply bounded backpressure per partition."
                .to_string(),
            author_id: Some("bot:600042".to_string()),
            author_name: "OpsBot".to_string(),
            author_kind: fabushi_harness::FeedAuthorKind::Bot,
            author_bot_id: Some(600_042),
            tags: vec!["muted_quantum_promo".to_string(), "architecture".to_string()],
            moment_origin: fabushi_harness::FeedPostOrigin::BotAutonomous,
            created_at_ms: 1_700_000_020_000,
            updated_at_ms: 1_700_000_020_000,
            ..Default::default()
        });
        assert!(
            db.get_moment_post_by_id("fpost_srv_cb_muted", Some(1001))
                .unwrap()
                .is_none(),
            "warm-profile callback must honor owner's muted_topics in u1.feed"
        );
    }
}
