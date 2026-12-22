//! Unified desktop local harness handle (`FabushiLocalHarness`).
//!
//! Consolidates desktop brand path resolution (`~/.fabushi/` primary with read-only legacy
//! fallback), `FABUSHI_*` environment resolution, unified WAL SQLite state (`FabushiStateDb`),
//! single-use value-bound approval tracking (`ApprovalLedger`), and per-account runtime directory
//! coordination for Agent, Browser, Workspace, and Coding Host subsystems.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bot_browser::orchestrator::BotBrowserOrchestrator;
use chrono::Utc;
use fabushi_harness::brand::{
    BRAND_NAME, BRAND_SLUG, BrandConfigPaths, BrandEnvResolver, KeyringServicePolicy,
    ResolvedEnvVar, ResolvedPath,
};
use fabushi_harness::computer_use::{
    CuaDriverSidecarConfig, ENV_CUA_DRIVER_BIN, FabushiLiteModeService,
    LiveComputerUseCoordinator, SidecarAvailability,
};
use fabushi_harness::engine::FabushiTaskOrchestrator;
use fabushi_harness::federation::FabushiFederationService;
use fabushi_harness::feed::FabushiFeedService;
use fabushi_harness::gateway::InputGuardrailPreflight;
use fabushi_harness::mcp::StdioMcpPool;
use fabushi_harness::memory::{FabushiMemoryService, L1MemoryLimits};
use fabushi_harness::proactive::{
    FabushiProactiveService, ProactiveError, ProactiveProbeBackend, ProactiveTurnExecutor,
};
use fabushi_harness::scheduler::FabushiScheduler;
use fabushi_harness::BotActivityStore;
use fabushi_harness::security::approval::ApprovalLedger;
use fabushi_harness::server_ops::FabushiBotsOps;
use fabushi_harness::storage::{CrashRecoveryReport, FabushiStateDb, StorageError};
use fabushi_harness::workflows::{
    ExecutionSurface, FabushiWorkflowService, VaultWorkflowSecretResolver, WorkflowAiDriver,
    WorkflowBootRecoveryReport, WorkflowBrowserBackend, WorkflowComputerBackend, WorkflowEventSink,
    WorkflowServiceError,
};
use fabushi_harness::ToolExecutor;
use gpui_telegram_agent::hermes::DynamicBotBrowserWorkflowBackend;
use gpui_telegram_client::net::api_computers::shared_remote_engine;
use gpui_telegram_proto::computer_contracts::HostCapabilitiesDto;
use parking_lot::RwLock;

use crate::views::app_shell::shell_bot_browser::{user_bot_browser_dir, user_local_fabushi_dir};
use crate::views::app_shell::shell_coding_host::user_coding_host_dir;

/// Canonical filename of the unified local harness SQLite database under each storage root.
pub const FABUSHI_STATE_DB_FILE: &str = "fabushi_state.db";

/// Breadcrumb file under `~/.fabushi/` recording Desktop's active persistent storage root so
/// `fabushi workflow` CLI can automatically discover Desktop's workflow database.
pub const LAST_DESKTOP_DATA_DIR_BREADCRUMB: &str = "last_desktop_data_dir.txt";

/// Canonical Fabushi portable workflow file extension (preferred on export).
pub const FABUSHI_WORKFLOW_FILE_EXTENSION: &str = "fabushi-workflow.json";

/// Legacy portable workflow file extension retained for read-only import compatibility.
pub const LEGACY_WORKFLOW_FILE_EXTENSION: &str = "openbot-workflow.json";

/// Canonical Fabushi portable workflow JSON `format` identifier.
pub const FABUSHI_WORKFLOW_EXPORT_FORMAT: &str = "fabushi.workflow";

/// Legacy portable workflow JSON `format` identifier retained for backward-compatible imports.
pub const LEGACY_WORKFLOW_EXPORT_FORMAT: &str = "openbot.workflow";

static EPHEMERAL_HARNESS_SEQ: AtomicU64 = AtomicU64::new(1);

/// Non-blocking snapshot of the current Desktop host's CUA 2.0 backend and background control
/// capabilities, published by [`FabushiLocalHarness`] for UI surfaces without blocking render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCuaCapabilitySummary {
    pub active_backend: String,
    pub os: String,
    pub a11y_supported: bool,
    pub background_input_supported: bool,
    pub window_capture_supported: bool,
    pub focus_auto_restore_supported: bool,
    pub sidecar_available: bool,
    pub limitation: Option<String>,
}

static PUBLISHED_LOCAL_CUA_SUMMARY: RwLock<Option<LocalCuaCapabilitySummary>> = RwLock::new(None);

fn build_local_cua_summary(
    native_caps: &HostCapabilitiesDto,
    coordinator: Option<&LiveComputerUseCoordinator>,
) -> LocalCuaCapabilitySummary {
    let sidecar_available = coordinator.is_some_and(LiveComputerUseCoordinator::is_sidecar_available);
    let bg_input_supported = native_caps.background_input.supported
        || native_caps.background_pixel_input_supported
        || sidecar_available;
    let window_capture_supported =
        native_caps.single_window_capture_supported || native_caps.window_capture.supported;
    let active_backend = coordinator
        .map(LiveComputerUseCoordinator::active_backend_label)
        .or_else(|| {
            native_caps
                .active_cua_backend
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| {
            if bg_input_supported {
                "Fabushi Native CUA 2.0 (Background)".to_string()
            } else {
                "Fabushi Native CUA 2.0".to_string()
            }
        });
    let limitation = native_caps
        .background_input
        .limitation
        .as_deref()
        .filter(|_| !bg_input_supported)
        .or_else(|| {
            native_caps
                .a11y
                .limitation
                .as_deref()
                .filter(|_| !native_caps.a11y.supported)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    LocalCuaCapabilitySummary {
        active_backend,
        os: native_caps.os.clone(),
        a11y_supported: native_caps.a11y.supported,
        background_input_supported: bg_input_supported,
        window_capture_supported,
        focus_auto_restore_supported: native_caps.focus_auto_restore_supported,
        sidecar_available,
        limitation,
    }
}

fn publish_local_cua_summary(
    native_caps: &HostCapabilitiesDto,
    coordinator: &LiveComputerUseCoordinator,
) -> LocalCuaCapabilitySummary {
    let summary = build_local_cua_summary(native_caps, Some(coordinator));
    *PUBLISHED_LOCAL_CUA_SUMMARY.write() = Some(summary.clone());
    summary
}

/// Returns the latest non-blocking [`LocalCuaCapabilitySummary`] published by
/// [`FabushiLocalHarness`] (falling back directly to the native CUA runtime's capabilities if
/// the local harness has not yet booted).
pub fn current_local_cua_capability_summary() -> LocalCuaCapabilitySummary {
    if let Some(cached) = PUBLISHED_LOCAL_CUA_SUMMARY.read().as_ref() {
        return cached.clone();
    }
    let native_caps = shared_remote_engine().cua_runtime.get_capabilities();
    build_local_cua_summary(&native_caps, None)
}

fn is_path_inside_temp_dir(path: &Path) -> bool {
    let temp_dir = std::env::temp_dir();
    if path.starts_with(&temp_dir) {
        return true;
    }
    if let (Ok(canon_path), Ok(canon_temp)) =
        (std::fs::canonicalize(path), std::fs::canonicalize(&temp_dir))
    {
        if canon_path.starts_with(&canon_temp) {
            return true;
        }
    }
    false
}

fn write_cli_discovery_breadcrumb_at(breadcrumb_path: &Path, storage_root: &Path) {
    if is_path_inside_temp_dir(storage_root) {
        return;
    }
    if let Some(parent) = breadcrumb_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(breadcrumb_path, storage_root.to_string_lossy().as_bytes());
}

/// Strips legacy gateway/CLI prefixes and suffixes (e.g. `"Magpie "`, `" (Magpie)"`,
/// `" (OpenCode CLI)"`) from user-facing provider or subscription labels without altering
/// underlying provider identifiers.
pub fn strip_legacy_gateway_brand(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let next = s
            .strip_prefix("Magpie ")
            .or_else(|| s.strip_prefix("magpie "))
            .unwrap_or(s)
            .trim();
        let next = next
            .strip_suffix(" (Magpie)")
            .or_else(|| next.strip_suffix(" (magpie)"))
            .or_else(|| next.strip_suffix("(Magpie)"))
            .or_else(|| next.strip_suffix(" (OpenCode CLI)"))
            .or_else(|| next.strip_suffix("(OpenCode CLI)"))
            .unwrap_or(next)
            .trim();
        if next == s {
            break;
        }
        s = next;
    }
    s.to_string()
}

/// Returns `true` if `filename` matches either the canonical `.fabushi-workflow.json` extension
/// or the legacy `.openbot-workflow.json` extension.
pub fn is_supported_workflow_filename(filename: &str) -> bool {
    let lower = filename.trim().to_ascii_lowercase();
    lower.ends_with(&format!(".{FABUSHI_WORKFLOW_FILE_EXTENSION}"))
        || lower.ends_with(&format!(".{LEGACY_WORKFLOW_FILE_EXTENSION}"))
}

/// Returns `true` if `format_tag` is accepted when importing a portable workflow JSON envelope.
pub fn is_supported_workflow_export_format(format_tag: &str) -> bool {
    let trimmed = format_tag.trim();
    trimmed == FABUSHI_WORKFLOW_EXPORT_FORMAT || trimmed == LEGACY_WORKFLOW_EXPORT_FORMAT
}

struct EphemeralHarnessDir(PathBuf);

impl Drop for EphemeralHarnessDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Single local desktop runtime anchor owned by [`crate::views::shell::AppShell`].
///
/// All local desktop subsystems (`shell_bot_browser`, `shell_bot_fusion`, `shell_orca`,
/// `shell_coding_host`, `shell_community`) coordinate storage roots, brand config/env lookups,
/// durable state, 3-tier memory, unified workflow scheduling/execution, autonomous personal feed,
/// and approval policy through this handle instead of constructing parallel roots independently.
pub struct FabushiLocalHarness {
    brand_paths: BrandConfigPaths,
    state_db: Arc<FabushiStateDb>,
    workflow_service: Arc<FabushiWorkflowService>,
    workflow_browser_backend: Arc<DynamicBotBrowserWorkflowBackend>,
    workflow_scheduler_started: Arc<AtomicBool>,
    workflows_root: PathBuf,
    memory_service: Option<Arc<FabushiMemoryService>>,
    scheduler: Arc<FabushiScheduler>,
    feed_service: Arc<FabushiFeedService>,
    federation_service: Arc<FabushiFederationService>,
    task_orchestrator: Arc<FabushiTaskOrchestrator>,
    lite_mode: Arc<FabushiLiteModeService>,
    input_guardrails: Arc<InputGuardrailPreflight>,
    feed_scheduler_started: AtomicBool,
    proactive_service: Arc<FabushiProactiveService>,
    proactive_scheduler_started: AtomicBool,
    approvals: Arc<ApprovalLedger>,
    bot_policies: Arc<fabushi_harness::security::BotPolicyStore>,
    activity_store: Arc<BotActivityStore>,
    stdio_mcp_pool: Arc<StdioMcpPool>,
    computer_use: Arc<LiveComputerUseCoordinator>,
    cua_sidecar_probe_started: Arc<AtomicBool>,
    keyring_policy: KeyringServicePolicy,
    app_root_dir: PathBuf,
    storage_root: PathBuf,
    account_scope_slug: Option<String>,
    ephemeral_state_db: bool,
    // Declared LAST so `workflow_service`, `feed_service`, `proactive_service`, `scheduler`,
    // `memory_service`, and `state_db` drop and release SQLite/WAL handles before temp dir removal.
    _ephemeral_dir_guard: Option<EphemeralHarnessDir>,
}

impl std::fmt::Debug for FabushiLocalHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiLocalHarness")
            .field("brand", &BRAND_NAME)
            .field("primary_config_dir", &self.brand_paths.primary_config_dir())
            .field("app_root_dir", &self.app_root_dir)
            .field("storage_root", &self.storage_root)
            .field("workflows_root", &self.workflows_root)
            .field("account_scope_slug", &self.account_scope_slug)
            .field("state_db_path", &self.state_db.path())
            .field(
                "workflow_scheduler_started",
                &self.workflow_scheduler_started.load(Ordering::Acquire),
            )
            .field("has_workflow_ai_driver", &self.workflow_service.has_ai_driver())
            .field("memory_service_ready", &self.memory_service.is_some())
            .field(
                "feed_scheduler_started",
                &self.feed_scheduler_started.load(Ordering::Relaxed),
            )
            .field(
                "proactive_scheduler_started",
                &self.proactive_scheduler_started.load(Ordering::Relaxed),
            )
            .field("active_cua_backend", &self.computer_use.active_backend_label())
            .field("ephemeral_state_db", &self.ephemeral_state_db)
            .finish()
    }
}

impl FabushiLocalHarness {
    /// Opens a persistent `FabushiLocalHarness` anchored to the active `AppShell` storage root
    /// (`preferences_dir`), while using detected `~/.fabushi/` (with read-only legacy fallback)
    /// for global brand configuration resolution.
    pub fn open_for_shell(
        app_root_dir: impl Into<PathBuf>,
        storage_root: impl Into<PathBuf>,
        account_scope_slug: Option<String>,
    ) -> Result<Self, StorageError> {
        let app_root_dir = app_root_dir.into();
        let storage_root = storage_root.into();
        let brand_paths =
            BrandConfigPaths::detect().unwrap_or_else(|| BrandConfigPaths::for_home(&app_root_dir));
        Self::open_for_shell_with_brand_paths(
            brand_paths,
            app_root_dir,
            storage_root,
            account_scope_slug,
        )
    }

    /// Opens a persistent `FabushiLocalHarness` with an explicit [`BrandConfigPaths`] resolver.
    pub fn open_for_shell_with_brand_paths(
        brand_paths: BrandConfigPaths,
        app_root_dir: impl Into<PathBuf>,
        storage_root: impl Into<PathBuf>,
        account_scope_slug: Option<String>,
    ) -> Result<Self, StorageError> {
        let app_root_dir = app_root_dir.into();
        let storage_root = storage_root.into();
        let db_path = storage_root.join(FABUSHI_STATE_DB_FILE);
        Self::open_with_db_path(
            brand_paths,
            app_root_dir,
            storage_root,
            account_scope_slug,
            db_path,
            false,
        )
    }

    /// Opens an ephemeral fail-safe `FabushiLocalHarness` whose `FabushiStateDb` resides in a
    /// process-isolated temp directory while keeping logical `storage_root` intact.
    pub fn open_ephemeral(
        app_root_dir: impl Into<PathBuf>,
        storage_root: impl Into<PathBuf>,
        account_scope_slug: Option<String>,
    ) -> Result<Self, StorageError> {
        let app_root_dir = app_root_dir.into();
        let storage_root = storage_root.into();
        let brand_paths =
            BrandConfigPaths::detect().unwrap_or_else(|| BrandConfigPaths::for_home(&app_root_dir));
        let seq = EPHEMERAL_HARNESS_SEQ.fetch_add(1, Ordering::Relaxed);
        let db_dir = std::env::temp_dir().join(format!(
            "fabushi-local-harness-{}-{}",
            std::process::id(),
            seq
        ));
        let db_path = db_dir.join(FABUSHI_STATE_DB_FILE);
        Self::open_with_db_path(
            brand_paths,
            app_root_dir,
            storage_root,
            account_scope_slug,
            db_path,
            true,
        )
    }

    fn open_with_db_path(
        brand_paths: BrandConfigPaths,
        app_root_dir: PathBuf,
        storage_root: PathBuf,
        account_scope_slug: Option<String>,
        db_path: PathBuf,
        ephemeral_state_db: bool,
    ) -> Result<Self, StorageError> {
        let db_dir = db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| storage_root.clone());
        let ephemeral_dir_guard = if ephemeral_state_db {
            Some(EphemeralHarnessDir(db_dir.clone()))
        } else {
            None
        };
        let workflows_root = if ephemeral_state_db {
            db_path
                .parent()
                .map(|p| p.join("workflows"))
                .unwrap_or_else(|| storage_root.join("workflows"))
        } else {
            storage_root.join("workflows")
        };
        let apps_root = if ephemeral_state_db {
            db_dir.join("apps")
        } else if std::env::var("GPUI_OFFLINE_TEST").is_ok() {
            storage_root.join("fapp_apps")
        } else {
            brand_paths.primary_file_for_write("apps")
        };
        let (state_db, _recovery) = FabushiStateDb::open_with_recovery(db_path)?;
        let state_db = Arc::new(state_db);
        let workflow_browser_backend = Arc::new(DynamicBotBrowserWorkflowBackend::new_empty());
        let workflow_service = Arc::new(
            FabushiWorkflowService::new(Arc::clone(&state_db), workflows_root.clone())
                .with_apps_root(apps_root)
                .with_default_surface(ExecutionSurface::Desktop)
                .with_browser_backend(
                    Arc::clone(&workflow_browser_backend) as Arc<dyn WorkflowBrowserBackend>
                )
                .with_secret_resolver(Arc::new(
                    VaultWorkflowSecretResolver::open_default_os_keyring(),
                )),
        );
        let memory_l1_dir = db_dir.join("memory");
        let memory_search_cache = db_dir.join("fabushi_search_cache.db");
        let memory_service = FabushiMemoryService::open(
            memory_l1_dir,
            Arc::clone(&state_db),
            memory_search_cache,
            L1MemoryLimits::default(),
        )
        .ok()
        .map(Arc::new);
        let scheduler = Arc::clone(workflow_service.scheduler());
        let feed_service = Arc::new(FabushiFeedService::new(
            Arc::clone(&state_db),
            memory_service.clone(),
        ));
        let local_bots_ops = memory_service
            .as_ref()
            .map(|mem| Arc::new(FabushiBotsOps::new(Arc::clone(&state_db), Arc::clone(mem))));
        let federation_service = Arc::new(FabushiFederationService::new(
            Arc::clone(&state_db),
            local_bots_ops,
        ));
        let task_orchestrator = Arc::new(FabushiTaskOrchestrator::new(Arc::clone(&state_db)));
        let lite_mode = Arc::new(FabushiLiteModeService::new(Arc::clone(&state_db)));
        let input_guardrails = Arc::new(InputGuardrailPreflight::default());
        let keyring_policy = KeyringServicePolicy::for_component(
            "desktop",
            &[
                "com.gpui-telegram.desktop",
                "com.gpui-telegram.bot-browser",
                "com.gpui-telegram.orca",
            ],
        );
        let approvals = Arc::new(ApprovalLedger::new());
        let bot_policies = Arc::new(fabushi_harness::security::BotPolicyStore::new(Arc::clone(
            &state_db,
        )));
        let proactive_service = Arc::new(FabushiProactiveService::new(
            Arc::clone(&state_db),
            Arc::clone(&scheduler),
            Arc::clone(&bot_policies),
            Some(Arc::clone(&feed_service)),
            memory_service.clone(),
        ));
        let activity_store = Arc::new(BotActivityStore::new(Arc::clone(&state_db)));
        let _ = activity_store.recover_stale_on_boot();
        let native_caps = shared_remote_engine().cua_runtime.get_capabilities();
        let sidecar_cfg = CuaDriverSidecarConfig::default();
        let initial_sidecar = if sidecar_cfg.discover_binary().is_some() {
            SidecarAvailability::Unavailable {
                reason: "cua-driver binary detected; awaiting async probe verification".to_string(),
                install_hint: "Install MIT `cua-driver` on PATH or set `FABUSHI_CUA_DRIVER_BIN`, or use Fabushi Native CUA 2.0.".to_string(),
            }
        } else {
            SidecarAvailability::Unavailable {
                reason: "cua-driver binary not found on PATH or FABUSHI_CUA_DRIVER_BIN".to_string(),
                install_hint: "Install MIT `cua-driver` on PATH or set `FABUSHI_CUA_DRIVER_BIN`, or use Fabushi Native CUA 2.0.".to_string(),
            }
        };
        let host_caps = LiveComputerUseCoordinator::build_host_capabilities(
            true,
            native_caps.a11y.supported,
            native_caps.background_input.supported || native_caps.background_pixel_input_supported,
            native_caps.single_window_capture_supported || native_caps.window_capture.supported,
            initial_sidecar,
        );
        let explicit_sidecar_bin = std::env::var(ENV_CUA_DRIVER_BIN)
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let computer_use = Arc::new(
            LiveComputerUseCoordinator::from_env_with_approvals(Arc::clone(&approvals), host_caps)
                .with_prefer_sidecar(explicit_sidecar_bin),
        );
        publish_local_cua_summary(&native_caps, &computer_use);
        let harness = Self {
            brand_paths,
            state_db,
            workflow_service,
            workflow_browser_backend,
            workflow_scheduler_started: Arc::new(AtomicBool::new(false)),
            workflows_root,
            memory_service,
            scheduler,
            feed_service,
            federation_service,
            task_orchestrator,
            lite_mode,
            input_guardrails,
            feed_scheduler_started: AtomicBool::new(false),
            proactive_service,
            proactive_scheduler_started: AtomicBool::new(false),
            approvals,
            bot_policies,
            activity_store,
            stdio_mcp_pool: Arc::new(StdioMcpPool::new()),
            computer_use,
            cua_sidecar_probe_started: Arc::new(AtomicBool::new(false)),
            keyring_policy,
            app_root_dir,
            storage_root,
            account_scope_slug,
            ephemeral_state_db,
            _ephemeral_dir_guard: ephemeral_dir_guard,
        };
        let _ = harness.record_harness_anchor();
        #[cfg(not(test))]
        harness.record_cli_discovery_breadcrumb();
        Ok(harness)
    }

    #[cfg(not(test))]
    fn record_cli_discovery_breadcrumb(&self) {
        if self.ephemeral_state_db {
            return;
        }
        if let Some(detected) = BrandConfigPaths::detect() {
            let breadcrumb = detected.primary_file_for_write(LAST_DESKTOP_DATA_DIR_BREADCRUMB);
            write_cli_discovery_breadcrumb_at(&breadcrumb, &self.storage_root);
        }
    }

    fn record_harness_anchor(&self) -> Result<(), StorageError> {
        let payload = serde_json::json!({
            "brand": BRAND_NAME,
            "slug": BRAND_SLUG,
            "primary_config_dir": self.brand_paths.primary_config_dir().to_string_lossy(),
            "storage_root": self.storage_root.to_string_lossy(),
            "workflows_root": self.workflows_root.to_string_lossy(),
            "account_scope_slug": self.account_scope_slug,
            "ephemeral_state_db": self.ephemeral_state_db,
            "updated_at": Utc::now().to_rfc3339(),
        });
        self.state_db
            .kv_set("desktop.harness.anchor", &payload.to_string())
    }

    /// Canonical display brand name (`"Fabushi"`).
    pub fn brand_name(&self) -> &'static str {
        BRAND_NAME
    }

    /// Canonical lowercase brand slug (`"fabushi"`).
    pub fn brand_slug(&self) -> &'static str {
        BRAND_SLUG
    }

    /// Returns `true` if this handle is still bound to the exact storage root and account scope.
    pub fn matches_scope(&self, storage_root: &Path, account_scope_slug: Option<&str>) -> bool {
        self.storage_root == storage_root
            && self.account_scope_slug.as_deref() == account_scope_slug
    }

    pub fn brand_paths(&self) -> &BrandConfigPaths {
        &self.brand_paths
    }

    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    /// Returns the durable SQLite-backed per-bot runtime policy store (`BotPolicyStore`).
    pub fn bot_policies(&self) -> Arc<fabushi_harness::security::BotPolicyStore> {
        Arc::clone(&self.bot_policies)
    }

    /// Returns the durable SQLite-backed per-bot activity journal (`BotActivityStore`).
    pub fn activity_store(&self) -> Arc<BotActivityStore> {
        Arc::clone(&self.activity_store)
    }

    /// Returns the single unified [`FabushiWorkflowService`] shared by Desktop UI, local AI tools,
    /// and the background reactive scheduler.
    pub fn workflow_service(&self) -> Arc<FabushiWorkflowService> {
        Arc::clone(&self.workflow_service)
    }

    /// Returns the shared process-multiplexed [`StdioMcpPool`] used by local desktop STDIO MCP connectors.
    pub fn stdio_mcp_pool(&self) -> Arc<StdioMcpPool> {
        Arc::clone(&self.stdio_mcp_pool)
    }

    /// Returns the live Layer-1 Computer-Use coordinator ([`LiveComputerUseCoordinator`]) uniting
    /// policy enforcement, capability-aware backend routing, and optional lazy `cua-driver` sidecar
    /// execution for local desktop agents.
    pub fn computer_use_coordinator(&self) -> Arc<LiveComputerUseCoordinator> {
        Arc::clone(&self.computer_use)
    }

    /// Returns the single shared Layer-1 [`fabushi_harness::computer_use::CuaFusionSessionController`]
    /// coordinating 4-mode interaction state, privacy scopes, instant commands, safety floor,
    /// Guide/Draw overlays, element tables, and Six-Clock telemetry across Desktop UI & local agents.
    pub fn cua_fusion_controller(
        &self,
    ) -> Arc<fabushi_harness::computer_use::CuaFusionSessionController> {
        Arc::clone(self.computer_use.fusion())
    }

    /// Synchronizes `shared_remote_engine()`'s [`fabushi_remote_engine::HumanInputArbiter`] mode
    /// and pointer tolerance with the active Desktop CUA 3.0 interaction state.
    pub fn sync_cua_human_input_arbiter(
        &self,
        mode: fabushi_harness::computer_use::CuaInteractionMode,
        tolerance: fabushi_remote_engine::PointerTolerance,
    ) {
        let arbiter = shared_remote_engine().cua_runtime.input_arbiter();
        arbiter.set_mode(
            crate::views::app_shell::desktop_computer_provider::interaction_mode_to_arbiter_mode(
                mode,
            ),
        );
        arbiter.set_pointer_tolerance(tolerance);
    }

    /// Synchronizes active Guide/Draw annotations for `session_id` into the native OS draw overlay.
    pub fn sync_cua_draw_overlay_for_session(&self, session_id: &str) {
        crate::views::app_shell::desktop_computer_provider::sync_session_draw_overlay(
            &self.computer_use,
            session_id,
        );
    }

    /// Returns the honest, live human-readable label for the active host CUA backend.
    pub fn active_cua_backend_label(&self) -> String {
        self.computer_use.active_backend_label()
    }

    /// Re-probes native `FabushiCuaRuntime` host capabilities, updates the live coordinator, and
    /// publishes a fresh non-blocking UI summary snapshot.
    pub fn refresh_computer_use_capabilities(&self) -> LocalCuaCapabilitySummary {
        let native_caps = shared_remote_engine().cua_runtime.get_capabilities();
        self.computer_use.update_native_capabilities(
            native_caps.a11y.supported,
            native_caps.background_input.supported || native_caps.background_pixel_input_supported,
            native_caps.single_window_capture_supported || native_caps.window_capture.supported,
        );
        publish_local_cua_summary(&native_caps, &self.computer_use)
    }

    /// Asynchronously probes the optional `cua-driver` binary (`FABUSHI_CUA_DRIVER_BIN` / PATH),
    /// refreshes live native capabilities, and updates the published UI summary snapshot.
    pub async fn probe_computer_use_sidecar(&self) -> SidecarAvailability {
        let availability = self.computer_use.probe_and_refresh_sidecar().await;
        let _ = self.refresh_computer_use_capabilities();
        availability
    }

    /// Idempotently spawns a background Tokio task to probe the optional `cua-driver` sidecar
    /// without ever blocking GPUI's UI thread.
    pub fn spawn_cua_sidecar_probe_on(&self, handle: &tokio::runtime::Handle) {
        if self
            .cua_sidecar_probe_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let coordinator = Arc::clone(&self.computer_use);
        handle.spawn(async move {
            let _ = coordinator.probe_and_refresh_sidecar().await;
            let native_caps = shared_remote_engine().cua_runtime.get_capabilities();
            coordinator.update_native_capabilities(
                native_caps.a11y.supported,
                native_caps.background_input.supported
                    || native_caps.background_pixel_input_supported,
                native_caps.single_window_capture_supported || native_caps.window_capture.supported,
            );
            publish_local_cua_summary(&native_caps, &coordinator);
        });
    }

    /// Managed internal workflow scripts & workdir root (`<storage_root>/workflows`).
    pub fn workflows_root(&self) -> &Path {
        &self.workflows_root
    }

    /// Late-binds Desktop's shared [`BotBrowserOrchestrator`] (backed by CEF 156 / CDP) into the
    /// live [`FabushiWorkflowService`] so internal `BrowserScript` workflows drive Fabushi's
    /// built-in browser with persistent cookies and automatic login/CAPTCHA checkpointing.
    pub fn attach_browser_orchestrator(&self, orchestrator: Arc<BotBrowserOrchestrator>) {
        self.workflow_browser_backend.set_orchestrator(orchestrator);
    }

    /// Installs or replaces the Desktop [`WorkflowEventSink`] receiving scheduled run completions,
    /// failures, and human-checkpoint takeover alerts directly on Layer-1 [`FabushiWorkflowService`].
    pub fn set_event_sink(&self, sink: Arc<dyn WorkflowEventSink>) {
        self.workflow_service.set_event_sink(sink);
    }

    /// Late-binds or replaces the live [`WorkflowAiDriver`] directly on Layer-1
    /// [`FabushiWorkflowService`] without restarting the scheduler.
    pub fn set_ai_driver(&self, driver: Arc<dyn WorkflowAiDriver>) {
        self.workflow_service.set_ai_driver(driver);
    }

    /// Returns `true` if a live [`WorkflowAiDriver`] is currently bound.
    pub fn has_ai_driver(&self) -> bool {
        self.workflow_service.has_ai_driver()
    }

    /// Late-binds or replaces the live zero-token [`WorkflowComputerBackend`] directly on Layer-1
    /// [`FabushiWorkflowService`] without restarting the scheduler.
    pub fn set_computer_backend(&self, backend: Arc<dyn WorkflowComputerBackend>) {
        self.workflow_service.set_computer_backend(backend);
    }

    /// Returns `true` if a live [`WorkflowComputerBackend`] is currently bound.
    pub fn has_computer_backend(&self) -> bool {
        self.workflow_service.has_computer_backend()
    }

    /// Late-binds or replaces the live [`ToolExecutor`] directly on Layer-1
    /// [`FabushiWorkflowService`] without restarting the scheduler.
    pub fn set_tool_executor(&self, exec: Arc<dyn ToolExecutor>) {
        self.workflow_service.set_tool_executor(exec);
    }

    /// Returns `true` if a live [`ToolExecutor`] is currently bound.
    pub fn has_tool_executor(&self) -> bool {
        self.workflow_service.has_tool_executor()
    }

    /// Late-binds or replaces the live zero-token [`fabushi_harness::workflows::WorkflowWasmBackend`]
    /// directly on Layer-1 [`FabushiWorkflowService`] for cross-platform `.zip` plugin `logic/plugin.wasm` automations.
    pub fn set_wasm_backend(
        &self,
        backend: Arc<dyn fabushi_harness::workflows::WorkflowWasmBackend>,
    ) {
        self.workflow_service.set_wasm_backend(backend);
    }

    /// Returns `true` if a live [`fabushi_harness::workflows::WorkflowWasmBackend`] is currently bound.
    pub fn has_wasm_backend(&self) -> bool {
        self.workflow_service.has_wasm_backend()
    }

    /// Late-binds or replaces the live [`fabushi_harness::workflows::WorkflowPluginBackend`]
    /// directly on Layer-1 [`FabushiWorkflowService`] for `RunOp::PluginInvoke` workflow nodes.
    pub fn set_plugin_backend(
        &self,
        backend: Arc<dyn fabushi_harness::workflows::WorkflowPluginBackend>,
    ) {
        self.workflow_service.set_plugin_backend(backend);
    }

    /// Returns `true` if a live [`fabushi_harness::workflows::WorkflowPluginBackend`] is currently bound.
    pub fn has_plugin_backend(&self) -> bool {
        self.workflow_service.has_plugin_backend()
    }

    /// Wires Desktop's [`fabushi_harness::apps::HostBridgeDispatcher`] into both
    /// `WorkflowWasmBackend` (for direct `RunOp::WasmAutomation`) and `WorkflowPluginBackend`
    /// (for `RunOp::PluginInvoke`, chaining registered plugin automations first and falling back
    /// cleanly to headless `wasmi` scheduled execution when a plugin exposes WASM directly).
    pub fn attach_plugin_dispatcher(
        &self,
        dispatcher: Arc<fabushi_harness::apps::HostBridgeDispatcher>,
    ) {
        let wasm_backend = Arc::new(
            fabushi_harness::apps::automation_lifecycle::HostBridgeWorkflowWasmBackend::new(
                dispatcher,
            ),
        );
        self.workflow_service
            .set_wasm_backend(Arc::clone(&wasm_backend) as Arc<dyn fabushi_harness::workflows::WorkflowWasmBackend>);
        self.workflow_service.set_plugin_backend(Arc::new(
            DesktopCompositeWorkflowPluginBackend {
                workflow_service: Arc::downgrade(&self.workflow_service),
                wasm_backend,
            },
        ));
    }

    /// Late-binds Desktop's live [`WorkflowAiDriver`] into the unified [`FabushiWorkflowService`]
    /// so `AiStep` workflow nodes and natural-language routines execute through the real host LLM.
    pub fn set_workflow_ai_driver(&self, driver: Arc<dyn WorkflowAiDriver>) {
        self.workflow_service.set_ai_driver(driver);
    }

    /// Returns `true` if a live [`WorkflowAiDriver`] has already been attached to this harness.
    pub fn has_workflow_ai_driver(&self) -> bool {
        self.workflow_service.has_ai_driver()
    }

    /// Idempotently starts the background reactive [`fabushi_harness::FabushiScheduler`] when
    /// already running inside a Tokio runtime context.
    pub fn start_workflow_scheduler(
        &self,
    ) -> Result<Option<WorkflowBootRecoveryReport>, WorkflowServiceError> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Ok(None);
        }
        if self
            .workflow_scheduler_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(None);
        }
        match self.workflow_service.start_scheduler_background() {
            Ok(report) => Ok(Some(report)),
            Err(err) => {
                self.workflow_scheduler_started
                    .store(false, Ordering::Release);
                Err(err)
            }
        }
    }

    /// Idempotently starts the background reactive scheduler on an explicit Tokio runtime handle
    /// (safe to call from GPUI's main OS thread).
    pub fn start_workflow_scheduler_on(
        &self,
        handle: &tokio::runtime::Handle,
    ) -> Result<Option<WorkflowBootRecoveryReport>, WorkflowServiceError> {
        let _guard = handle.enter();
        self.start_workflow_scheduler()
    }

    pub fn is_workflow_scheduler_started(&self) -> bool {
        self.workflow_scheduler_started.load(Ordering::Acquire)
    }

    pub fn memory_service(&self) -> Option<&Arc<FabushiMemoryService>> {
        self.memory_service.as_ref()
    }

    pub fn scheduler(&self) -> &Arc<FabushiScheduler> {
        &self.scheduler
    }

    pub fn feed_service(&self) -> &Arc<FabushiFeedService> {
        &self.feed_service
    }

    /// Returns the single Layer-1 [`FabushiFederationService`] managing decentralized
    /// external Site-as-a-Bot onboarding, Skills, MiniApps/Games, and Swipe Feed items.
    pub fn federation_service(&self) -> &Arc<FabushiFederationService> {
        &self.federation_service
    }

    /// Returns the single Layer-1 [`FabushiTaskOrchestrator`] coordinating evidence-grounded
    /// durable task lifecycles, profile conflict scheduling, and role-scoped whiteboards.
    pub fn task_orchestrator(&self) -> &Arc<FabushiTaskOrchestrator> {
        &self.task_orchestrator
    }

    /// Returns the single Layer-1 [`FabushiLiteModeService`] providing model-free allowlisted
    /// direct controller sessions.
    pub fn lite_mode(&self) -> &Arc<FabushiLiteModeService> {
        &self.lite_mode
    }

    /// Returns the single Layer-1 [`InputGuardrailPreflight`] enforcing fail-closed model
    /// input preflight checks.
    pub fn input_guardrails(&self) -> &Arc<InputGuardrailPreflight> {
        &self.input_guardrails
    }

    /// Returns the single Layer-1 [`FabushiProactiveService`] managing durable prospective
    /// commitments, zero-token Tier-0 watchers, Horvitz/PRISM/GUM delivery gating, and
    /// sleep-time dreaming consolidation on top of the shared `FabushiScheduler`.
    pub fn proactive_service(&self) -> &Arc<FabushiProactiveService> {
        &self.proactive_service
    }

    /// Late-binds a live [`ProactiveProbeBackend`] (e.g. `AgentProactiveProbeBackend`) into
    /// [`FabushiProactiveService`] once `FabushiBotHost` finishes bootstrapping.
    pub fn set_proactive_probe_backend(&self, backend: Arc<dyn ProactiveProbeBackend>) {
        self.proactive_service.set_probe_backend(Some(backend));
    }

    /// Late-binds a live [`ProactiveTurnExecutor`] (e.g. `AgentProactiveTurnExecutor`) into
    /// [`FabushiProactiveService`] once `FabushiBotHost` finishes bootstrapping.
    pub fn set_proactive_turn_executor(&self, executor: Arc<dyn ProactiveTurnExecutor>) {
        self.proactive_service.set_turn_executor(Some(executor));
    }

    /// Idempotently registers `proactive:` jobs on the shared `FabushiScheduler` and starts the
    /// proactive timing wheel on `runtime` (safe to call from GPUI's main OS thread).
    pub fn start_proactive_scheduler(
        &self,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ProactiveError> {
        if self
            .proactive_scheduler_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let _guard = runtime.enter();
        match self.proactive_service.start_scheduler() {
            Ok(()) => Ok(()),
            Err(err) => {
                self.proactive_scheduler_started
                    .store(false, Ordering::Release);
                Err(err)
            }
        }
    }

    /// Binds this local harness's [`FabushiWorkflowService`], [`FabushiScheduler`],
    /// [`FabushiFeedService`], and [`FabushiMemoryService`] into the desktop composite feed driver
    /// so real workflow alerts, memory facts, and multi-bot user profile signals flow into Feed.
    pub fn bind_desktop_feed_driver(
        &self,
        driver: &crate::views::app_shell::desktop_feed_driver::DesktopCompositeFeedDriver,
    ) {
        driver.attach_harness_services(self.workflow_service(), Arc::clone(&self.scheduler));
        driver.attach_profile_services(Arc::clone(&self.feed_service), self.memory_service.clone());
    }

    /// Binds a Tokio runtime handle and starts the local zero-polling autonomous Editorial Feed
    /// scheduler idempotently (safe to call from GPUI's main UI thread).
    pub fn start_autonomous_feed_scheduler(&self, runtime: &tokio::runtime::Handle) {
        self.feed_service.set_runtime_handle(runtime.clone());
        if !self.feed_scheduler_started.swap(true, Ordering::AcqRel) {
            if self
                .feed_service
                .start_autonomous_scheduler_on(Arc::clone(&self.scheduler), runtime)
                .is_err()
            {
                self.feed_scheduler_started.store(false, Ordering::Release);
            }
        }
    }
    pub fn startup_recovery(&self) -> &CrashRecoveryReport {
        self.state_db.startup_recovery()
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    pub fn keyring_policy(&self) -> &KeyringServicePolicy {
        &self.keyring_policy
    }

    pub fn app_root_dir(&self) -> &Path {
        &self.app_root_dir
    }

    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    pub fn account_scope_slug(&self) -> Option<&str> {
        self.account_scope_slug.as_deref()
    }

    pub fn is_ephemeral_state_db(&self) -> bool {
        self.ephemeral_state_db
    }

    /// Resolves an environment variable using `FABUSHI_*` priority with read-only legacy fallback.
    pub fn resolve_env(&self, suffix: &str) -> Option<ResolvedEnvVar> {
        BrandEnvResolver::resolve(suffix)
    }

    /// Resolves an environment variable using a custom lookup closure (useful for deterministic tests).
    pub fn resolve_env_with_lookup<F>(&self, suffix: &str, lookup: F) -> Option<ResolvedEnvVar>
    where
        F: Fn(&str) -> Option<String>,
    {
        BrandEnvResolver::resolve_with_lookup(suffix, lookup)
    }

    /// Resolves an existing brand config file preferring `~/.fabushi/<rel>` with read-only legacy
    /// fallback across `~/.openbot`, `~/.hermes`, and `~/.config/gpui_telegram`.
    pub fn resolve_brand_config_file(
        &self,
        relative_path: impl AsRef<Path>,
    ) -> Option<ResolvedPath> {
        self.brand_paths.resolve_existing(relative_path)
    }

    /// Returns the canonical write target under `~/.fabushi/<rel>` (never writes to legacy dirs).
    pub fn canonical_brand_write_path(&self, relative_path: impl AsRef<Path>) -> PathBuf {
        self.brand_paths.primary_file_for_write(relative_path)
    }

    /// Resolves the account-scoped local agent workspace directory (`<storage_root>/openbot`).
    pub fn resolve_agent_workspace_dir(storage_root: &Path) -> PathBuf {
        storage_root.join("openbot")
    }

    /// Returns the coordinated local agent workspace directory for `shell_bot_fusion` and workflows.
    pub fn agent_workspace_dir(&self) -> PathBuf {
        Self::resolve_agent_workspace_dir(&self.storage_root)
    }

    /// Returns the coordinated local workspace directory for the `shell_orca` compatibility facade.
    pub fn orca_workspace_dir(&self) -> PathBuf {
        self.storage_root.join("orca")
    }

    /// Returns the coordinated per-account browser profile/vault directory for `shell_bot_browser`.
    pub fn bot_browser_dir(&self, user_id: Option<u64>) -> PathBuf {
        match user_id {
            Some(uid) => user_bot_browser_dir(&self.storage_root, uid),
            None => self.storage_root.join("bot_browser"),
        }
    }

    /// Returns the coordinated per-account local Fabushi bot host directory for `shell_bot_browser`.
    pub fn local_fabushi_dir(&self, user_id: u64) -> PathBuf {
        user_local_fabushi_dir(&self.storage_root, user_id)
    }

    /// Returns the coordinated per-account local coding host directory for `shell_coding_host`.
    pub fn coding_host_dir(&self, user_id: u64) -> PathBuf {
        user_coding_host_dir(&self.storage_root, user_id)
    }

    /// Returns the shared desktop browser-engine runtime root (`<app_root_dir>/global/browser-engine`).
    pub fn shared_browser_engine_root(&self) -> PathBuf {
        self.app_root_dir.join("global").join("browser-engine")
    }

    /// Records a mounted local runtime subsystem root in `FabushiStateDb` for unified lifecycle inspection.
    pub fn record_runtime_component(&self, component: &str, root: &Path) {
        let key = format!("desktop.runtime.{component}");
        let payload = serde_json::json!({
            "component": component,
            "root": root.to_string_lossy(),
            "account_scope_slug": self.account_scope_slug,
            "updated_at": Utc::now().to_rfc3339(),
        });
        let _ = self.state_db.kv_set(&key, &payload.to_string());
    }

    /// Reads the last recorded JSON metadata for a mounted desktop runtime subsystem.
    pub fn read_runtime_component(&self, component: &str) -> Option<String> {
        let key = format!("desktop.runtime.{component}");
        self.state_db.kv_get(&key).ok().flatten()
    }

    /// Returns `true` if a live [`WorkflowEventSink`] has already been bound to this harness.
    pub fn has_event_sink(&self) -> bool {
        self.workflow_service.has_event_sink()
    }

    /// Revokes all single-use and session-scoped approvals associated with `session_id`.
    pub fn revoke_session_approvals(&self, session_id: &str) {
        self.approvals.revoke_session(session_id);
    }
}

/// Composite Desktop [`fabushi_harness::workflows::WorkflowPluginBackend`] that invokes
/// registered `.zip` plugin automations via [`FabushiWorkflowService::invoke_registered_plugin_automation`]
/// first (covering pure scripts, browser/computer scripts, and registered WASM automations with
/// full cycle/depth guards), and cleanly falls back to headless `wasmi` scheduled execution via
/// [`fabushi_harness::apps::automation_lifecycle::HostBridgeWorkflowWasmBackend`] when a plugin
/// exposes WASM logic directly.
struct DesktopCompositeWorkflowPluginBackend {
    workflow_service: std::sync::Weak<FabushiWorkflowService>,
    wasm_backend: Arc<fabushi_harness::apps::automation_lifecycle::HostBridgeWorkflowWasmBackend>,
}

#[async_trait::async_trait]
impl fabushi_harness::workflows::WorkflowPluginBackend for DesktopCompositeWorkflowPluginBackend {
    async fn invoke_plugin(
        &self,
        req: &fabushi_harness::workflows::PluginInvokeRequest,
    ) -> Result<fabushi_harness::workflows::PluginInvokeOutcome, String> {
        use fabushi_harness::workflows::{
            PluginInvokeOutcome, WasmAutomationOutcome, WasmAutomationRequest, WorkflowWasmBackend,
        };

        let primary_err = if let Some(svc) = self.workflow_service.upgrade() {
            match svc.invoke_registered_plugin_automation(req).await {
                Ok(outcome) => return Ok(outcome),
                Err(err) => err,
            }
        } else {
            "FabushiWorkflowService is no longer alive".to_string()
        };

        // Only fall back to direct headless WASM invocation when no registered automation matched
        // (never bypass depth/cycle/validation/runtime errors!).
        if !primary_err.contains("no registered plugin automations found") {
            return Err(primary_err);
        }

        let wasm_req = WasmAutomationRequest {
            run_id: req.run_id.clone(),
            workflow_id: req.workflow_id.clone(),
            node_id: req.node_id.clone(),
            app_id: req.app_id.clone(),
            automation_id: req
                .automation_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "default".to_string()),
            params: req.params.clone(),
            trigger_payload: req.upstream_payload.clone(),
            dry_run: req.dry_run,
            surface: req.surface,
        };
        match self.wasm_backend.run_wasm_automation(&wasm_req).await {
            Ok(WasmAutomationOutcome::Completed {
                output,
                summary,
                markdown,
                notify,
                ..
            }) => Ok(PluginInvokeOutcome::Completed {
                output,
                summary,
                markdown,
                notify,
                tokens_used: 0,
            }),
            Ok(WasmAutomationOutcome::Skipped { reason, output, .. }) => {
                Ok(PluginInvokeOutcome::Skipped { reason, output })
            }
            Ok(WasmAutomationOutcome::NeedsHuman(takeover)) => {
                Ok(PluginInvokeOutcome::NeedsHuman(takeover))
            }
            Err(_) => Err(primary_err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use fabushi_harness::scheduler::{MisfirePolicy, ScheduleSpec};
    use fabushi_harness::workflows::{
        AiStepOutcome, AiStepRequest, ComputerRunOutcome, ComputerRunRequest, DurableWorkflow,
        FABUSHI_INTERNAL_RUNTIME, FlowNode, QuickScriptWorkflowRequest, SelfHealPatchProposal,
        WorkflowRunStatus, WorkflowRuntimeEvent,
    };

    #[tokio::test]
    async fn fabushi_local_harness_boots_workflow_service_and_runs_zero_token_script_dry_and_live()
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral FabushiLocalHarness");
        let svc = harness.workflow_service();

        let monthly = ScheduleSpec::Cron {
            expression: "0 9 1 * *".to_string(),
            timezone: Some("Asia/Shanghai".to_string()),
        };
        let previews = svc
            .preview_schedule(&monthly, 2)
            .expect("monthly Asia/Shanghai preview");
        assert_eq!(previews.len(), 2);
        assert!(
            previews[0].rfc3339.contains("T09:00:00+08:00"),
            "expected 09:00 +08:00 monthly fire, got {:?}",
            previews[0]
        );

        let rec = svc
            .create_quick_script_workflow(QuickScriptWorkflowRequest {
                workflow_id: Some("desktop_tax_check".to_string()),
                name: "Monthly Tax Script".to_string(),
                description: "Desktop local pure-script workflow".to_string(),
                owner_bot_id: None,
                owner_user_id: None,
                target_chat_id: None,
                deliver_to_chat: false,
                interpreter: Some("sh".to_string()),
                inline_script: Some("echo desktop_wf:$FABUSHI_WORKFLOW_DRY_RUN".to_string()),
                program: None,
                args: Vec::new(),
                cwd: None,
                env: Default::default(),
                timeout_secs: Some(30),
                schedule: Some(monthly),
                misfire_policy: MisfirePolicy::RunOnceOnWake {
                    misfire_grace_secs: None,
                },
                enabled: true,
            })
            .expect("create quick script workflow");
        assert_eq!(rec.workflow_id, "desktop_tax_check");

        let dry = svc
            .run_workflow_now("desktop_tax_check", true, serde_json::Value::Null)
            .await
            .expect("dry-run must execute");
        assert_eq!(dry.status, WorkflowRunStatus::Completed);
        assert_eq!(dry.runtime, FABUSHI_INTERNAL_RUNTIME);
        assert_eq!(dry.llm_tokens_used, 0);
        assert!(dry.dry_run);
        assert!(
            dry.traces
                .iter()
                .any(|t| t.stdout_preview.as_deref().unwrap_or("").contains("desktop_wf:1")),
            "dry-run trace must capture real stdout, got {:?}",
            dry.traces
        );

        let live = svc
            .run_workflow_now("desktop_tax_check", false, serde_json::Value::Null)
            .await
            .expect("live run must execute");
        assert_eq!(live.status, WorkflowRunStatus::Completed);
        assert_eq!(live.llm_tokens_used, 0);
        assert!(!live.dry_run);
        assert!(
            live.traces
                .iter()
                .any(|t| t.stdout_preview.as_deref().unwrap_or("").contains("desktop_wf:0")),
            "live trace must capture real stdout, got {:?}",
            live.traces
        );

        // Background scheduler starts idempotently inside Tokio context without panicking.
        let started = harness
            .start_workflow_scheduler()
            .expect("start_workflow_scheduler");
        assert!(started.is_some());
        assert!(harness.is_workflow_scheduler_started());
        let second = harness
            .start_workflow_scheduler()
            .expect("idempotent second call");
        assert!(second.is_none());
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn fabushi_local_harness_dynamic_slots_and_runtime_event_delivery_fields_work() {
        struct CaptureSink {
            events: Arc<RwLock<Vec<WorkflowRuntimeEvent>>>,
        }
        impl WorkflowEventSink for CaptureSink {
            fn on_event(&self, event: WorkflowRuntimeEvent) {
                self.events.write().push(event);
            }
        }

        struct TestAiDriver;
        #[async_trait]
        impl WorkflowAiDriver for TestAiDriver {
            async fn run_ai_step(
                &self,
                prompt: &str,
                _model: Option<&str>,
                _max_tokens: Option<u32>,
            ) -> Result<AiStepOutcome, String> {
                Ok(AiStepOutcome {
                    output: serde_json::json!({ "response_text": format!("ai:{prompt}") }),
                    tokens_used: 12,
                })
            }

            async fn run_ai_step_with_request(
                &self,
                req: &AiStepRequest,
            ) -> Result<AiStepOutcome, String> {
                Ok(AiStepOutcome {
                    output: serde_json::json!({
                        "response_text": format!("ai:{}:dry={}", req.prompt, req.dry_run),
                        "owner_bot_id": req.owner_bot_id,
                    }),
                    tokens_used: if req.dry_run { 0 } else { 15 },
                })
            }

            async fn propose_self_heal_patch(
                &self,
                _workflow: &DurableWorkflow,
                _failed_node: &FlowNode,
                _error_summary: &str,
            ) -> Result<SelfHealPatchProposal, String> {
                Err("not used in test".to_string())
            }
        }

        struct TestComputerBackend;
        #[async_trait]
        impl WorkflowComputerBackend for TestComputerBackend {
            async fn run_computer_script(
                &self,
                req: &ComputerRunRequest,
            ) -> Result<ComputerRunOutcome, String> {
                Ok(ComputerRunOutcome::completed(
                    serde_json::json!({ "app": req.app.target_app, "dry_run": req.dry_run }),
                    vec![serde_json::json!({ "ok": true })],
                    None,
                ))
            }
        }

        struct TestToolExecutor;
        #[async_trait]
        impl ToolExecutor for TestToolExecutor {
            async fn execute(
                &self,
                _session_id: &str,
                tool_name: &str,
                args: serde_json::Value,
            ) -> Result<serde_json::Value, String> {
                Ok(serde_json::json!({ "tool": tool_name, "args": args }))
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral FabushiLocalHarness");
        let svc = harness.workflow_service();

        assert!(!harness.has_event_sink());
        assert!(!harness.has_ai_driver());
        assert!(!harness.has_computer_backend());
        assert!(!harness.has_tool_executor());

        let captured = Arc::new(RwLock::new(Vec::new()));
        harness.set_event_sink(Arc::new(CaptureSink {
            events: Arc::clone(&captured),
        }));
        harness.set_ai_driver(Arc::new(TestAiDriver));
        harness.set_computer_backend(Arc::new(TestComputerBackend));
        harness.set_tool_executor(Arc::new(TestToolExecutor));

        assert!(harness.has_event_sink());
        assert!(svc.has_event_sink());
        assert!(harness.has_ai_driver());
        assert!(svc.has_ai_driver());
        assert!(harness.has_computer_backend());
        assert!(svc.has_computer_backend());
        assert!(harness.has_tool_executor());
        assert!(svc.has_tool_executor());

        svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
            workflow_id: Some("desktop_event_delivery".to_string()),
            name: "Delivery Test".to_string(),
            description: "Verifies enriched WorkflowRuntimeEvent fields".to_string(),
            owner_bot_id: Some("9001".to_string()),
            owner_user_id: Some("42".to_string()),
            target_chat_id: Some(777),
            deliver_to_chat: true,
            interpreter: Some("sh".to_string()),
            inline_script: Some("echo delivery_payload_ok".to_string()),
            program: None,
            args: Vec::new(),
            cwd: None,
            env: Default::default(),
            timeout_secs: Some(20),
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
        })
        .expect("create delivery workflow");

        let report = svc
            .run_workflow_now("desktop_event_delivery", false, serde_json::Value::Null)
            .await
            .expect("run delivery workflow");
        assert_eq!(report.status, WorkflowRunStatus::Completed);

        let events = captured.read();
        assert_eq!(events.len(), 1);
        match &events[0] {
            WorkflowRuntimeEvent::RunCompleted {
                workflow_id,
                owner_bot_id,
                owner_user_id,
                target_chat_id,
                deliver_to_chat,
                trigger_source,
                output_summary,
                ..
            } => {
                assert_eq!(workflow_id, "desktop_event_delivery");
                assert_eq!(owner_bot_id.as_deref(), Some("9001"));
                assert_eq!(owner_user_id.as_deref(), Some("42"));
                assert_eq!(*target_chat_id, Some(777));
                assert!(*deliver_to_chat);
                assert_eq!(trigger_source, "manual");
                assert!(
                    output_summary.contains("delivery_payload_ok"),
                    "expected stdout in output_summary, got: {output_summary}"
                );
            }
            other => panic!("expected RunCompleted event, got {other:?}"),
        }
    }

    #[test]
    fn cli_discovery_breadcrumb_skips_temp_dirs_and_writes_persistent_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let breadcrumb = tmp
            .path()
            .join("fabushi_home")
            .join(LAST_DESKTOP_DATA_DIR_BREADCRUMB);

        assert!(is_path_inside_temp_dir(tmp.path()));
        write_cli_discovery_breadcrumb_at(&breadcrumb, tmp.path());
        assert!(
            !breadcrumb.exists(),
            "temp dir storage_root must never be written as CLI discovery breadcrumb"
        );

        let persistent = Path::new("/fabushi-persistent-home/accounts/u42");
        assert!(!is_path_inside_temp_dir(persistent));
        write_cli_discovery_breadcrumb_at(&breadcrumb, persistent);
        let recorded = std::fs::read_to_string(&breadcrumb).expect("read breadcrumb");
        assert_eq!(recorded.as_str(), persistent.to_string_lossy().as_ref());
    }

    #[tokio::test]
    async fn fabushi_local_harness_wires_live_cua_coordinator_honestly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral FabushiLocalHarness");
        let coord = harness.computer_use_coordinator();
        let caps = coord.capabilities();
        assert!(caps.native_engine_available);
        // Before probing, sidecar is never faked as available.
        assert!(!coord.is_sidecar_available());

        let label = harness.active_cua_backend_label();
        assert!(
            label.starts_with("Fabushi Native CUA 2.0"),
            "unexpected initial CUA backend label: {label}"
        );

        let probed = harness.probe_computer_use_sidecar().await;
        let summary = current_local_cua_capability_summary();
        assert_eq!(summary.sidecar_available, probed.is_available());
        assert!(!summary.active_backend.is_empty());
    }

    struct RecordingTestAiDriver;

    #[async_trait::async_trait]
    impl WorkflowAiDriver for RecordingTestAiDriver {
        async fn run_ai_step(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
        ) -> Result<AiStepOutcome, String> {
            Ok(AiStepOutcome {
                output: serde_json::json!({ "response": format!("ack:{prompt}") }),
                tokens_used: 12,
            })
        }

        async fn run_ai_step_with_context(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
            owner_bot_id: Option<&str>,
            workflow_id: &str,
        ) -> Result<AiStepOutcome, String> {
            Ok(AiStepOutcome {
                output: serde_json::json!({
                    "response": format!("ack:{workflow_id}:{}:{prompt}", owner_bot_id.unwrap_or("none"))
                }),
                tokens_used: 18,
            })
        }

        async fn propose_self_heal_patch(
            &self,
            _workflow: &DurableWorkflow,
            _failed_node: &FlowNode,
            _error_summary: &str,
        ) -> Result<SelfHealPatchProposal, String> {
            Err("self_heal_patch_proposal_requires_explicit_approval".to_string())
        }
    }

    #[tokio::test]
    async fn fabushi_local_harness_late_binds_workflow_ai_driver_and_activity_store() {
        use fabushi_harness::workflows::{FlowNodeKind, SelfHealPolicy, WorkflowRunOptions};
        use fabushi_harness::{BotActivityKind, BotActivityStatus, RecordBotActivityInput};

        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral FabushiLocalHarness");
        assert!(!harness.has_workflow_ai_driver());

        let wf = DurableWorkflow {
            workflow_id: "wf_ai_late_bind".to_string(),
            name: "AI Late Bind".to_string(),
            version: 1,
            description: "Verify dynamic AI driver wiring".to_string(),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: "manual".to_string(),
                    },
                ),
                FlowNode::new(
                    "ai_1",
                    "AI Step",
                    FlowNodeKind::AiStep {
                        prompt_template: "hello".to_string(),
                        model: None,
                        max_tokens: None,
                        bound_plugin_app_ids: Vec::new(),
                        bound_plugin_automation_id: None,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        };

        let before = harness
            .workflow_service()
            .engine()
            .run_with_options(
                &wf,
                WorkflowRunOptions {
                    dry_run: false,
                    trigger_source: "manual".to_string(),
                    inputs: serde_json::json!({ "owner_bot_id": "bot-99" }),
                    surface: ExecutionSurface::Desktop,
                    strict_zero_token: false,
                    owner_bot_id: Some("bot-99".to_string()),
                    ..WorkflowRunOptions::default()
                },
            )
            .await
            .expect("engine run returns failed report");
        assert_eq!(before.status, WorkflowRunStatus::Failed);
        assert!(
            before
                .error
                .as_deref()
                .unwrap_or("")
                .contains("no WorkflowAiDriver configured for AiStep"),
            "expected fail-closed error before attach, got {:?}",
            before.error
        );

        harness.set_workflow_ai_driver(Arc::new(RecordingTestAiDriver));
        assert!(harness.has_workflow_ai_driver());

        let after = harness
            .workflow_service()
            .engine()
            .run_with_options(
                &wf,
                WorkflowRunOptions {
                    dry_run: false,
                    trigger_source: "manual".to_string(),
                    inputs: serde_json::json!({ "owner_bot_id": "bot-99" }),
                    surface: ExecutionSurface::Desktop,
                    strict_zero_token: false,
                    owner_bot_id: Some("bot-99".to_string()),
                    ..WorkflowRunOptions::default()
                },
            )
            .await
            .expect("engine run succeeds after attaching AI driver");
        assert_eq!(after.status, WorkflowRunStatus::Completed);
        assert_eq!(after.llm_tokens_used, 18);
        assert!(
            after.traces.iter().any(|t| {
                t.output
                    .as_ref()
                    .and_then(|v| v.get("response"))
                    .and_then(serde_json::Value::as_str)
                    == Some("ack:wf_ai_late_bind:bot-99:hello")
            }),
            "expected routed context output, got {:?}",
            after.traces
        );

        let rec = harness
            .activity_store()
            .record(RecordBotActivityInput {
                bot_id: "bot-99".to_string(),
                kind: BotActivityKind::Tool,
                title: "search".to_string(),
                detail: "found 3 results".to_string(),
                status: BotActivityStatus::Completed,
                source_ref: Some("workflow:wf_ai_late_bind".to_string()),
                topic_id: None,
                created_at_ms: None,
            })
            .expect("record bot activity");
        let list = harness
            .activity_store()
            .list_for_bot("bot-99", 5)
            .expect("list bot activity");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].event_id, rec.event_id);
    }

    #[tokio::test]
    async fn fabushi_local_harness_mounts_proactive_service_with_commitment_lifecycle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral FabushiLocalHarness");
        let proactive = harness.proactive_service();

        let created = proactive
            .create_commitment(fabushi_harness::CreateCommitmentInput {
                bot_id: "777000".to_string(),
                chat_id: Some("1001".to_string()),
                title: "Watch release build".to_string(),
                goal: "Notify once CI finishes".to_string(),
                kind: fabushi_harness::CommitmentKind::WatchJob,
                ..Default::default()
            })
            .expect("create proactive commitment");

        let active = proactive
            .list_commitments(Some("777000"), false, 10)
            .expect("list active commitments");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, created.id);

        let snoozed = proactive
            .snooze_commitment(&created.id, 3_600)
            .expect("snooze commitment");
        assert_eq!(snoozed.status, fabushi_harness::CommitmentStatus::Snoozed);

        let cancelled = proactive
            .cancel_commitment(&created.id)
            .expect("cancel commitment");
        assert_eq!(cancelled.status, fabushi_harness::CommitmentStatus::Cancelled);

        let remaining = proactive
            .list_commitments(Some("777000"), false, 10)
            .expect("list remaining active commitments");
        assert!(remaining.is_empty());
    }
}
