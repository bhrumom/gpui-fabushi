//! Minimal OpenBot Host Runtime Compatibility Facade (`OpenBotHostRuntime`).

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::brand::{BrandConfigPaths, BrandEnvResolver, ResolvedEnvVar, ResolvedPath};
use openbot_storage::OpenBotDatabase;
use parking_lot::RwLock;

use crate::agent_lifecycle::AgentLifecycleService;
use crate::attention_registry::AttentionRegistry;
use crate::context_compactor::ContextCompactor;
use crate::drain_scheduler::{BootRecoveryReport, DrainScheduler};
use crate::error::RuntimeResult;
use crate::platform::{MarketplaceService, PlatformServices, RoutineEngine, WorkflowEngine};
use crate::providers::ProviderRuntimeManager;
use crate::skill_mcp_service::{McpGateway, SkillService};

/// Resolves a runtime environment variable via [`BrandEnvResolver`], prioritizing
/// `FABUSHI_<SUFFIX>` with read-only fallback to legacy prefixes.
pub fn resolve_runtime_env(suffix: &str) -> Option<ResolvedEnvVar> {
    BrandEnvResolver::resolve(suffix)
}

/// Resolves the canonical runtime data directory using a custom env lookup closure.
pub fn resolve_default_runtime_data_dir_with_env<F>(lookup: F) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(var) = BrandEnvResolver::resolve_with_lookup("DATA_DIR", &lookup) {
        return PathBuf::from(var.value.trim());
    }
    if let Some(var) = BrandEnvResolver::resolve_with_lookup("USER_DATA", &lookup) {
        return PathBuf::from(var.value.trim());
    }
    if let Some(paths) = BrandConfigPaths::detect_with_env(&lookup) {
        return paths.primary_config_dir().to_path_buf();
    }
    PathBuf::from(".fabushi")
}

/// Resolves the canonical writable runtime data directory (`~/.fabushi/` or `FABUSHI_DATA_DIR`).
pub fn resolve_default_runtime_data_dir() -> PathBuf {
    resolve_default_runtime_data_dir_with_env(|k| std::env::var(k).ok())
}

/// Locates an existing runtime file starting from `~/.fabushi/` with read-only legacy fallback.
pub fn resolve_existing_runtime_path_with_env<F>(
    relative_path: impl AsRef<Path>,
    lookup: F,
) -> Option<ResolvedPath>
where
    F: Fn(&str) -> Option<String>,
{
    BrandConfigPaths::detect_with_env(lookup)?.resolve_existing(relative_path)
}

/// Compatibility host facade owning the active legacy runtime services for a single `<data_dir>`.
pub struct OpenBotHostRuntime {
    data_dir: PathBuf,
    database: OpenBotDatabase,
    providers: Arc<ProviderRuntimeManager>,
    agents: Arc<AgentLifecycleService>,
    compactor: Arc<ContextCompactor>,
    attention: Arc<AttentionRegistry>,
    scheduler: Arc<DrainScheduler>,
    skills: Arc<SkillService>,
    mcp: Arc<McpGateway>,
    platform: Arc<PlatformServices>,
    boot_recovery: BootRecoveryReport,
    expired_attention_on_boot: usize,
    extensions: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl OpenBotHostRuntime {
    /// Opens or creates the host runtime under the canonical Fabushi data directory.
    pub fn open_default() -> RuntimeResult<Arc<Self>> {
        Self::open(resolve_default_runtime_data_dir())
    }

    /// Opens or creates `<data_dir>/openbot.db`, wires active compatibility services, and recovers boot state.
    pub fn open(data_dir: impl AsRef<Path>) -> RuntimeResult<Arc<Self>> {
        let data_dir = data_dir.as_ref().to_path_buf();
        fs::create_dir_all(&data_dir)?;

        let openbot_db_path = data_dir.join("openbot.db");
        let database = OpenBotDatabase::open(&openbot_db_path)?;

        let providers = ProviderRuntimeManager::open(database.clone(), &data_dir)?;
        let agents =
            AgentLifecycleService::new(database.clone(), &data_dir, Arc::clone(&providers))?;
        let compactor = ContextCompactor::new(database.clone());
        let attention = AttentionRegistry::open(database.clone(), &data_dir)?;
        let scheduler = DrainScheduler::new(
            database.clone(),
            Arc::clone(&providers),
            Arc::clone(&compactor),
            Arc::clone(&attention),
        )?;
        agents.attach_mailbox(scheduler.mailbox().clone());
        let skills = SkillService::open(database.clone(), &data_dir)?;
        let mcp = McpGateway::open(database.clone(), &data_dir)?;

        let platform = PlatformServices::open(database.clone(), &data_dir)?;
        platform.workflows.attach_providers(Arc::clone(&providers));

        let boot_recovery = scheduler.recover_boot_state()?;
        let expired_attention_on_boot = attention.expire_stale();

        let runtime = Arc::new(Self {
            data_dir,
            database,
            providers,
            agents,
            compactor,
            attention,
            scheduler,
            skills,
            mcp,
            platform: Arc::clone(&platform),
            boot_recovery,
            expired_attention_on_boot,
            extensions: RwLock::new(HashMap::new()),
        });
        runtime.attach_extension(platform);
        Ok(runtime)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn database(&self) -> &OpenBotDatabase {
        &self.database
    }

    pub fn providers(&self) -> &Arc<ProviderRuntimeManager> {
        &self.providers
    }

    pub fn agents(&self) -> &Arc<AgentLifecycleService> {
        &self.agents
    }

    pub fn compactor(&self) -> &Arc<ContextCompactor> {
        &self.compactor
    }

    pub fn attention(&self) -> &Arc<AttentionRegistry> {
        &self.attention
    }

    pub fn scheduler(&self) -> &Arc<DrainScheduler> {
        &self.scheduler
    }

    pub fn skills(&self) -> &Arc<SkillService> {
        &self.skills
    }

    pub fn mcp(&self) -> &Arc<McpGateway> {
        &self.mcp
    }

    pub fn platform(&self) -> &Arc<PlatformServices> {
        &self.platform
    }

    pub fn routines(&self) -> &Arc<RoutineEngine> {
        &self.platform.routines
    }

    pub fn workflows(&self) -> &Arc<WorkflowEngine> {
        &self.platform.workflows
    }

    pub fn marketplace(&self) -> &Arc<MarketplaceService> {
        &self.platform.marketplace
    }

    pub fn boot_recovery(&self) -> &BootRecoveryReport {
        &self.boot_recovery
    }

    pub fn expired_attention_on_boot(&self) -> usize {
        self.expired_attention_on_boot
    }

    /// Attaches a typed runtime extension to this host.
    pub fn attach_extension<T: Send + Sync + 'static>(&self, extension: Arc<T>) {
        self.extensions.write().insert(TypeId::of::<T>(), extension);
    }

    /// Retrieves a previously attached typed runtime extension.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.extensions
            .read()
            .get(&TypeId::of::<T>())
            .and_then(|arc| Arc::clone(arc).downcast::<T>().ok())
    }
}
