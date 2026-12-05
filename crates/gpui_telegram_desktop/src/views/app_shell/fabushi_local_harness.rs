//! Unified desktop local harness handle (`FabushiLocalHarness`).
//!
//! Consolidates desktop brand path resolution (`~/.fabushi/` primary with read-only legacy
//! fallback), `FABUSHI_*` environment resolution, unified WAL SQLite state (`FabushiStateDb`),
//! single-use value-bound approval tracking (`ApprovalLedger`), and per-account runtime directory
//! coordination for Agent, Browser, Workspace, and Coding Host subsystems.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use fabushi_harness::brand::{
    BRAND_NAME, BRAND_SLUG, BrandConfigPaths, BrandEnvResolver, KeyringServicePolicy,
    ResolvedEnvVar, ResolvedPath,
};
use fabushi_harness::security::approval::ApprovalLedger;
use fabushi_harness::storage::{CrashRecoveryReport, FabushiStateDb, StorageError};

use crate::views::app_shell::shell_bot_browser::{user_bot_browser_dir, user_local_fabushi_dir};
use crate::views::app_shell::shell_coding_host::user_coding_host_dir;

/// Canonical filename of the unified local harness SQLite database under each storage root.
pub const FABUSHI_STATE_DB_FILE: &str = "fabushi_state.db";

/// Canonical Fabushi portable workflow file extension (preferred on export).
pub const FABUSHI_WORKFLOW_FILE_EXTENSION: &str = "fabushi-workflow.json";

/// Legacy portable workflow file extension retained for read-only import compatibility.
pub const LEGACY_WORKFLOW_FILE_EXTENSION: &str = "openbot-workflow.json";

/// Canonical Fabushi portable workflow JSON `format` identifier.
pub const FABUSHI_WORKFLOW_EXPORT_FORMAT: &str = "fabushi.workflow";

/// Legacy portable workflow JSON `format` identifier retained for backward-compatible imports.
pub const LEGACY_WORKFLOW_EXPORT_FORMAT: &str = "openbot.workflow";

static EPHEMERAL_HARNESS_SEQ: AtomicU64 = AtomicU64::new(1);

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
/// `shell_coding_host`) coordinate storage roots, brand config/env lookups, durable state,
/// and approval policy through this handle instead of constructing parallel roots independently.
pub struct FabushiLocalHarness {
    brand_paths: BrandConfigPaths,
    state_db: Arc<FabushiStateDb>,
    approvals: Arc<ApprovalLedger>,
    keyring_policy: KeyringServicePolicy,
    app_root_dir: PathBuf,
    storage_root: PathBuf,
    account_scope_slug: Option<String>,
    ephemeral_state_db: bool,
    // Declared LAST so `state_db` drops and releases SQLite/WAL handles before temp dir removal.
    _ephemeral_dir_guard: Option<EphemeralHarnessDir>,
}

impl std::fmt::Debug for FabushiLocalHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiLocalHarness")
            .field("brand", &BRAND_NAME)
            .field("primary_config_dir", &self.brand_paths.primary_config_dir())
            .field("app_root_dir", &self.app_root_dir)
            .field("storage_root", &self.storage_root)
            .field("account_scope_slug", &self.account_scope_slug)
            .field("state_db_path", &self.state_db.path())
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
        let ephemeral_dir_guard = if ephemeral_state_db {
            db_path
                .parent()
                .map(|dir| EphemeralHarnessDir(dir.to_path_buf()))
        } else {
            None
        };
        let (state_db, _recovery) = FabushiStateDb::open_with_recovery(db_path)?;
        let keyring_policy = KeyringServicePolicy::for_component(
            "desktop",
            &[
                "com.gpui-telegram.desktop",
                "com.gpui-telegram.bot-browser",
                "com.gpui-telegram.orca",
            ],
        );
        let harness = Self {
            brand_paths,
            state_db: Arc::new(state_db),
            approvals: Arc::new(ApprovalLedger::new()),
            keyring_policy,
            app_root_dir,
            storage_root,
            account_scope_slug,
            ephemeral_state_db,
            _ephemeral_dir_guard: ephemeral_dir_guard,
        };
        let _ = harness.record_harness_anchor();
        Ok(harness)
    }

    fn record_harness_anchor(&self) -> Result<(), StorageError> {
        let payload = serde_json::json!({
            "brand": BRAND_NAME,
            "slug": BRAND_SLUG,
            "primary_config_dir": self.brand_paths.primary_config_dir().to_string_lossy(),
            "storage_root": self.storage_root.to_string_lossy(),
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

    /// Revokes all single-use and session-scoped approvals associated with `session_id`.
    pub fn revoke_session_approvals(&self, session_id: &str) {
        self.approvals.revoke_session(session_id);
    }
}
