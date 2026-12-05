//! Unified `Send + Sync` runtime facade (`OrcaIdeFacade`) owning and coordinating all
//! M3.1, M3.2, and M3.3 subsystems alongside optional `Arc<orca_bots::OrcaBotsFacade>`
//! and [`UnifiedRpcDispatcher`].

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use orca_bots::OrcaBotsFacade;
use orca_core::LOCAL_EXECUTION_HOST_ID;
use orca_core::orchestration_protocol::{RpcRequestEnvelope, RpcResponseEnvelope};
use orca_core::workspace_layout::WorkspaceLayoutModel;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::accounts_usage::{AccountHomeManager, UsageRosterManager};
use crate::agent_catalog::AgentCatalog;
use crate::agent_status_hooks::AgentStatusEngine;
use crate::chat_journal::ChatJournalStore;
use crate::diff_review::{PersistentDiffReviewStore, TasksHubStore};
use crate::hibernation::HibernationController;
use crate::orchestration_engine::OrchestrationEngine;
use crate::plugin_host::{PluginHostV2, SkillRecoveryReport, TransactionalSkillInstaller};
use crate::ports_proxy::{ListeningPortScanner, LocalhostWorktreeLabelProxy};
use crate::profile_state::{
    FileKeyringMasterKeyProvider, KeyringMasterKeyProvider, OsKeyringMasterKeyProvider,
    ProfileStateAuthority, ProtectedSecretPersistence,
};
use crate::pty_multiplex::{MultiplexConfig, PtyMultiplexController};
use crate::rpc_dispatcher::{
    BrowserRuntimeBridge, DEFAULT_RPC_DEDUP_CAPACITY, E2eeV2SessionManager,
    RegisteredWorktreePort, RpcSubsystemHandles, UnifiedRpcDispatcher,
};
use crate::system_services::{
    ComputerUseService, EphemeralVmService, MobileEmulatorService, ShareableArtifactStore,
    SleepAwareHangWatchdog, SttDictationService,
};
use crate::vault_search::AiVaultSearchEngine;
use crate::worktree_manager::{RemovalRecoveryReport, WorktreeManager};
use crate::{OrcaIdeRuntimeError, Result, now_epoch_ms};

/// Configuration for initializing [`OrcaIdeFacade`].
#[derive(Clone)]
pub struct OrcaIdeConfig {
    pub data_dir: PathBuf,
    pub workspaces_root: PathBuf,
    pub host_id: String,
    pub plugins_enabled: bool,
    pub artifact_base_url: String,
    pub rpc_dedup_capacity: usize,
    pub keyring: Option<Arc<dyn KeyringMasterKeyProvider>>,
}

impl fmt::Debug for OrcaIdeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrcaIdeConfig")
            .field("data_dir", &self.data_dir)
            .field("workspaces_root", &self.workspaces_root)
            .field("host_id", &self.host_id)
            .field("plugins_enabled", &self.plugins_enabled)
            .field("artifact_base_url", &self.artifact_base_url)
            .field("rpc_dedup_capacity", &self.rpc_dedup_capacity)
            .finish()
    }
}

impl OrcaIdeConfig {
    /// Creates a standard production configuration with `host_id = "local"`.
    /// When `keyring` is left `None`, [`OrcaIdeFacade::open`] defaults to a persistent
    /// [`OsKeyringMasterKeyProvider`] under `com.fabushi.harness-secrets`.
    /// Reads `FABUSHI_ARTIFACT_BASE_URL` (with read-only legacy fallback to
    /// `ORCA_ARTIFACT_BASE_URL` via `fabushi_harness::brand::BrandEnvResolver`).
    pub fn new(data_dir: impl Into<PathBuf>, workspaces_root: impl Into<PathBuf>) -> Self {
        let artifact_base_url =
            fabushi_harness::brand::BrandEnvResolver::resolve("ARTIFACT_BASE_URL")
                .map(|resolved| resolved.value)
                .unwrap_or_else(|| "https://share.fabushi.local".to_string());
        Self {
            data_dir: data_dir.into(),
            workspaces_root: workspaces_root.into(),
            host_id: LOCAL_EXECUTION_HOST_ID.to_string(),
            plugins_enabled: true,
            artifact_base_url,
            rpc_dedup_capacity: DEFAULT_RPC_DEDUP_CAPACITY,
            keyring: None,
        }
    }

    /// Creates a default configuration anchored under the canonical `~/.fabushi/` brand root
    /// (`~/.fabushi/ide_data` and `~/.fabushi/workspaces`) resolved via
    /// [`fabushi_harness::brand::BrandConfigPaths`].
    pub fn default_for_brand() -> Self {
        if let Some(paths) = fabushi_harness::brand::BrandConfigPaths::detect() {
            Self::new(
                paths.primary_file_for_write("ide_data"),
                paths.primary_file_for_write("workspaces"),
            )
        } else {
            Self::new(
                PathBuf::from(".fabushi").join("ide_data"),
                PathBuf::from(".fabushi").join("workspaces"),
            )
        }
    }

    /// Creates a self-contained isolated configuration rooted under `root_dir`, wired to
    /// an isolated `0600` file keyring under `ide_data/.isolated_master.key` so headless
    /// and test environments never touch the host OS keychain while still persisting secrets
    /// across restarts within `root_dir`.
    pub fn isolated(root_dir: impl Into<PathBuf>) -> Self {
        let root = root_dir.into();
        let ide_data = root.join("ide_data");
        let workspaces = root.join("workspaces");
        let key_path = ide_data.join(".isolated_master.key");
        let mut cfg = Self::new(ide_data, workspaces);
        cfg.keyring = Some(Arc::new(FileKeyringMasterKeyProvider::new(key_path)));
        cfg
    }

    /// Configures an explicit [`KeyringMasterKeyProvider`].
    pub fn with_keyring(mut self, keyring: Arc<dyn KeyringMasterKeyProvider>) -> Self {
        self.keyring = Some(keyring);
        self
    }

    /// Configures a production [`OsKeyringMasterKeyProvider`] with an explicit `0600` file
    /// fallback path for headless environments where the OS keychain is unavailable.
    pub fn with_os_keyring_and_file_fallback(
        mut self,
        fallback_key_file: impl Into<PathBuf>,
    ) -> Self {
        let provider = OsKeyringMasterKeyProvider::for_data_dir(&self.data_dir)
            .with_explicit_file_fallback(fallback_key_file);
        self.keyring = Some(Arc::new(provider));
        self
    }
}

/// Summary returned by [`OrcaIdeFacade::sync_startup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdeStartupSyncReport {
    pub worktree_removals: RemovalRecoveryReport,
    pub skill_installs: SkillRecoveryReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bots_access_recovered: Option<usize>,
}

/// Unified `Send + Sync` facade owning all `orca_ide` runtime engines, optional
/// `Arc<OrcaBotsFacade>`, E2EE v2 session manager, layout models, and [`UnifiedRpcDispatcher`].
pub struct OrcaIdeFacade {
    config: OrcaIdeConfig,
    agent_catalog: AgentCatalog,
    secrets: Arc<ProtectedSecretPersistence>,
    handles: Arc<RpcSubsystemHandles>,
    rpc_dispatcher: UnifiedRpcDispatcher,
}

impl fmt::Debug for OrcaIdeFacade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrcaIdeFacade")
            .field("host_id", &self.config.host_id)
            .field("data_dir", &self.config.data_dir)
            .field("bots_attached", &self.handles.bots.is_some())
            .finish()
    }
}

impl OrcaIdeFacade {
    /// Opens and wires all persistent stores and runtime engines under `config`, optionally
    /// attaching an [`OrcaBotsFacade`] for unified `bots.*`/`groups.*`/`webhooks.*`/`automations.*` RPCs.
    pub fn open(config: OrcaIdeConfig, bots: Option<Arc<OrcaBotsFacade>>) -> Result<Self> {
        if config.host_id.trim().is_empty() {
            return Err(OrcaIdeRuntimeError::invalid_argument(
                "OrcaIdeConfig.host_id must be non-empty",
            ));
        }
        fs::create_dir_all(&config.data_dir)?;
        fs::create_dir_all(&config.workspaces_root)?;

        let keyring: Arc<dyn KeyringMasterKeyProvider> = match &config.keyring {
            Some(k) => k.clone(),
            None => Arc::new(OsKeyringMasterKeyProvider::for_data_dir(&config.data_dir)),
        };
        let secrets = Arc::new(ProtectedSecretPersistence::open(
            config.data_dir.join("protected_secrets.json"),
            keyring,
        )?);

        let orchestration = Arc::new(OrchestrationEngine::open(
            config.data_dir.join("orchestration.db"),
        )?);
        let chat_journal = Arc::new(ChatJournalStore::open(
            config.data_dir.join("chat_journal.db"),
        )?);
        let agent_status = Arc::new(AgentStatusEngine::new()?);
        let worktrees = Arc::new(WorktreeManager::open(config.data_dir.join("worktrees"))?);
        let port_scanner = Arc::new(ListeningPortScanner::new());
        let pty = Arc::new(PtyMultiplexController::open(
            config.data_dir.join("pty"),
            "default",
            config.host_id.clone(),
            "main",
            MultiplexConfig::default(),
        )?);
        let hibernation = Arc::new(HibernationController::default_controller());
        let accounts = Arc::new(AccountHomeManager::open(config.data_dir.join("accounts"))?);
        let usage_roster = Arc::new(UsageRosterManager::new());
        let profile_state = Arc::new(ProfileStateAuthority::open(
            config.data_dir.join("profile_state.db"),
        )?);
        let vault_search = Arc::new(AiVaultSearchEngine::open(
            config.data_dir.join("ai_vault_fts5.db"),
        )?);
        let diff_review = Arc::new(PersistentDiffReviewStore::open(
            config.data_dir.join("diff_review.db"),
        )?);
        let tasks_hub = Arc::new(TasksHubStore::open(config.data_dir.join("tasks_hub.db"))?);
        let plugin_host = Arc::new(PluginHostV2::open(
            config.data_dir.join("plugins_v2.db"),
            config.plugins_enabled,
        )?);
        let skill_installer = Arc::new(TransactionalSkillInstaller::open(
            config.data_dir.join("skill_installs.db"),
        )?);
        let computer_use = Arc::new(ComputerUseService::default());
        let mobile_emulator = Arc::new(MobileEmulatorService::default());
        let stt = Arc::new(SttDictationService::open(
            config.data_dir.join("stt"),
            None,
            None,
        )?);
        let artifacts = Arc::new(ShareableArtifactStore::open(
            config.data_dir.join("artifacts.db"),
            secrets.clone(),
            config.artifact_base_url.clone(),
        )?);
        let ephemeral_vm = Arc::new(EphemeralVmService::new());
        let watchdog = Arc::new(SleepAwareHangWatchdog::default());
        let e2ee = Arc::new(E2eeV2SessionManager::generate()?);

        let mut initial_layouts = BTreeMap::new();
        initial_layouts.insert(
            "default".to_string(),
            WorkspaceLayoutModel::new("default", config.host_id.clone(), "main"),
        );
        let layouts = Arc::new(RwLock::new(initial_layouts));

        let handles = Arc::new(RpcSubsystemHandles {
            host_id: config.host_id.clone(),
            orchestration,
            chat_journal,
            agent_status,
            worktrees,
            port_scanner,
            pty,
            hibernation,
            accounts,
            usage_roster,
            profile_state,
            vault_search,
            diff_review,
            tasks_hub,
            plugin_host,
            skill_installer,
            computer_use,
            mobile_emulator,
            stt,
            artifacts,
            ephemeral_vm,
            watchdog,
            e2ee,
            layouts,
            label_proxy: Arc::new(tokio::sync::OnceCell::new()),
            registered_ports: Arc::new(RwLock::new(Vec::new())),
            hook_server: Arc::new(tokio::sync::OnceCell::new()),
            hook_endpoint_dir: config.data_dir.join("hook_server"),
            mux_streams: Arc::new(RwLock::new(BTreeMap::new())),
            hibernated_tabs: Arc::new(RwLock::new(BTreeMap::new())),
            snapshot_writers: Arc::new(Mutex::new(BTreeMap::new())),
            browser_tabs: Arc::new(RwLock::new(BTreeMap::new())),
            browser_profiles: Arc::new(RwLock::new(BTreeMap::new())),
            browser_bridge: RwLock::new(None),
            browser_host_facts: Arc::new(
                fabushi_harness::browser_facts::HostFactsCollector::new(
                    &config.host_id,
                    "orca-ide-browser",
                ),
            ),
            secrets: secrets.clone(),
            closed_tab_tombstones: Arc::new(RwLock::new(BTreeMap::new())),
            bots,
        });
        let rpc_dispatcher = UnifiedRpcDispatcher::new(handles.clone(), config.rpc_dedup_capacity);

        Ok(Self {
            config,
            agent_catalog: AgentCatalog::new(),
            secrets,
            handles,
            rpc_dispatcher,
        })
    }

    /// Opens a standalone `OrcaIdeFacade` without an attached `OrcaBotsFacade`.
    pub fn open_standalone(config: OrcaIdeConfig) -> Result<Self> {
        Self::open(config, None)
    }

    /// Opens an `OrcaIdeFacade` wired directly to an `Arc<OrcaBotsFacade>`.
    pub fn open_with_bots(config: OrcaIdeConfig, bots: Arc<OrcaBotsFacade>) -> Result<Self> {
        Self::open(config, Some(bots))
    }

    pub fn config(&self) -> &OrcaIdeConfig {
        &self.config
    }

    pub fn orchestration(&self) -> &OrchestrationEngine {
        &self.handles.orchestration
    }

    pub fn chat_journal(&self) -> &ChatJournalStore {
        &self.handles.chat_journal
    }

    pub fn agent_catalog(&self) -> &AgentCatalog {
        &self.agent_catalog
    }

    pub fn agent_status(&self) -> &AgentStatusEngine {
        &self.handles.agent_status
    }

    pub fn worktrees(&self) -> &WorktreeManager {
        &self.handles.worktrees
    }

    pub fn port_scanner(&self) -> &ListeningPortScanner {
        &self.handles.port_scanner
    }

    pub fn label_proxy_port(&self) -> Option<u16> {
        self.handles.label_proxy.get().map(|p| p.port())
    }

    pub async fn ensure_label_proxy(&self) -> Result<Arc<LocalhostWorktreeLabelProxy>> {
        self.handles.ensure_label_proxy().await
    }

    pub fn registered_worktree_ports(&self) -> Vec<RegisteredWorktreePort> {
        self.handles.registered_ports.read().clone()
    }

    pub fn pty(&self) -> &PtyMultiplexController {
        &self.handles.pty
    }

    pub fn hibernation(&self) -> &HibernationController {
        &self.handles.hibernation
    }

    pub fn accounts(&self) -> &AccountHomeManager {
        &self.handles.accounts
    }

    pub fn usage_roster(&self) -> &UsageRosterManager {
        &self.handles.usage_roster
    }

    pub fn profile_state(&self) -> &ProfileStateAuthority {
        &self.handles.profile_state
    }

    pub fn secrets(&self) -> &ProtectedSecretPersistence {
        &self.secrets
    }

    pub fn vault_search(&self) -> &AiVaultSearchEngine {
        &self.handles.vault_search
    }

    pub fn diff_review(&self) -> &PersistentDiffReviewStore {
        &self.handles.diff_review
    }

    pub fn tasks_hub(&self) -> &TasksHubStore {
        &self.handles.tasks_hub
    }

    pub fn plugin_host(&self) -> &PluginHostV2 {
        &self.handles.plugin_host
    }

    pub fn skill_installer(&self) -> &TransactionalSkillInstaller {
        &self.handles.skill_installer
    }

    pub fn computer_use(&self) -> &ComputerUseService {
        &self.handles.computer_use
    }

    pub fn mobile_emulator(&self) -> &MobileEmulatorService {
        &self.handles.mobile_emulator
    }

    pub fn stt(&self) -> &SttDictationService {
        &self.handles.stt
    }

    pub fn artifacts(&self) -> &ShareableArtifactStore {
        &self.handles.artifacts
    }

    pub fn ephemeral_vm(&self) -> &EphemeralVmService {
        &self.handles.ephemeral_vm
    }

    pub fn watchdog(&self) -> &SleepAwareHangWatchdog {
        &self.handles.watchdog
    }

    pub fn e2ee(&self) -> &E2eeV2SessionManager {
        &self.handles.e2ee
    }

    pub fn layouts(&self) -> &RwLock<BTreeMap<String, WorkspaceLayoutModel>> {
        &self.handles.layouts
    }

    pub fn bots(&self) -> Option<&Arc<OrcaBotsFacade>> {
        self.handles.bots.as_ref()
    }

    pub fn rpc_dispatcher(&self) -> &UnifiedRpcDispatcher {
        &self.rpc_dispatcher
    }

    /// Attaches a live [`BrowserRuntimeBridge`] (e.g. `bot-browser`) to handle
    /// `browser.navigate` and `browser.snapshot` RPCs with real runtime state.
    pub fn attach_browser_bridge(&self, bridge: Arc<dyn BrowserRuntimeBridge>) {
        *self.handles.browser_bridge.write() = Some(bridge);
    }

    /// Detaches any installed [`BrowserRuntimeBridge`].
    pub fn clear_browser_bridge(&self) {
        *self.handles.browser_bridge.write() = None;
    }

    /// Returns whether a live [`BrowserRuntimeBridge`] is currently attached.
    pub fn has_browser_bridge(&self) -> bool {
        self.handles.browser_bridge.read().is_some()
    }

    /// Returns the host-authoritative [`fabushi_harness::browser_facts::HostFactsCollector`]
    /// tracking verified browser navigations and blocked SSRF attempts.
    pub fn browser_host_facts(&self) -> &Arc<fabushi_harness::browser_facts::HostFactsCollector> {
        &self.handles.browser_host_facts
    }

    /// Dispatches a Unified Runtime RPC v3 request across all `orca_ide` and `orca_bots` namespaces.
    pub async fn dispatch_rpc(&self, req: RpcRequestEnvelope) -> RpcResponseEnvelope {
        self.rpc_dispatcher.dispatch(req).await
    }

    /// Dispatches a Unified Runtime RPC v3 request scoped to an authenticated caller profile
    /// (e.g. `user:<id>`).
    pub async fn dispatch_rpc_for_profile(
        &self,
        req: RpcRequestEnvelope,
        caller_profile: &str,
    ) -> RpcResponseEnvelope {
        self.rpc_dispatcher
            .dispatch_with_caller_profile(req, Some(caller_profile))
            .await
    }

    /// Runs startup crash-recovery sweeps across worktree removals, transactional skill
    /// installs, and (if attached) `OrcaBotsFacade::sync_startup`.
    pub async fn sync_startup(&self) -> Result<IdeStartupSyncReport> {
        let now_ms = now_epoch_ms();
        let worktree_removals = self.handles.worktrees.recover_interrupted_removals(now_ms)?;
        let skill_installs = self
            .handles
            .skill_installer
            .recover_interrupted_installs(now_ms)?;
        let bots_access_recovered = if let Some(ref bots) = self.handles.bots {
            let report = bots.sync_startup().await?;
            Some(report.recovered_request_ids.len())
        } else {
            None
        };
        Ok(IdeStartupSyncReport {
            worktree_removals,
            skill_installs,
            bots_access_recovered,
        })
    }

    /// Gracefully shuts down attached runtime subsystems.
    pub async fn shutdown(&self) -> Result<()> {
        if let Some(ref bots) = self.handles.bots {
            bots.shutdown().await?;
        }
        Ok(())
    }
}
