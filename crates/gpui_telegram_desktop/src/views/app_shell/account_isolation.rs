//! Per-account filesystem storage layout, multi-account session registry, and safe owner-verified
//! legacy root migration for strict Desktop Account Isolation (账号隔离).
//!
//! Layout under `<app_root_dir>`:
//! - `global/accounts_registry.json` (`0o600` on Unix): saved sessions per `(server_url, user_id)` +
//!   currently active `scope_slug`.
//! - `global/migration_v2.json`: records whether legacy root-level data has been safely migrated.
//! - `global/preferences.json` & `global/settings`: pre-login UI preferences (theme/language only;
//!   never stores any account's passcode or user data).
//! - `accounts/<scope.slug>/`: hermetic per-account sandbox hosting:
//!   `client_cache.db`, `media/`, `community.db`, `tailnet_identity.json`, `session.json`,
//!   `preferences.json`, `settings`, `proxies.json`, `openbot-page-rail-pins-v1.json`,
//!   `openbot-chat-sidebar-v1.json`, `openbot/`, `bot_browser/`, `local_fabushi/`, `orca/`,
//!   and `coding_hosts/`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_telegram_client::{AccountScopeKey, ClientConfig, StoredSession};
use serde::{Deserialize, Serialize};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const ACCOUNTS_REGISTRY_FILE: &str = "accounts_registry.json";
pub const MIGRATION_V2_MARKER_FILE: &str = "migration_v2.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedAccountEntry {
    pub scope_slug: String,
    pub server_url: String,
    pub user_id: u64,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    pub token: String,
    pub session_id: String,
    pub created_at_ms: i64,
}

impl PersistedAccountEntry {
    pub fn to_stored_session(&self) -> StoredSession {
        StoredSession {
            server_url: self.server_url.clone(),
            user_id: self.user_id,
            username: self.username.clone(),
            token: self.token.clone(),
            session_id: self.session_id.clone(),
            created_at_ms: self.created_at_ms,
        }
    }

    pub fn from_stored(session: &StoredSession, display_name: Option<&str>) -> Self {
        let scope = AccountScopeKey::new(&session.server_url, session.user_id);
        let disp = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(session.username.as_str())
            .to_string();
        Self {
            scope_slug: scope.slug,
            server_url: ClientConfig::normalize_url(&session.server_url),
            user_id: session.user_id,
            username: session.username.clone(),
            display_name: disp,
            token: session.token.clone(),
            session_id: session.session_id.clone(),
            created_at_ms: session.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountsRegistryFile {
    pub version: u32,
    #[serde(default)]
    pub active_scope_slug: Option<String>,
    #[serde(default)]
    pub accounts: Vec<PersistedAccountEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MigrationV2Marker {
    version: u32,
    migrated_owner_slug: Option<String>,
    migrated_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct AccountStorageLayout {
    app_root_dir: PathBuf,
}

impl AccountStorageLayout {
    pub fn new(app_root_dir: impl Into<PathBuf>) -> Self {
        let normalized = Self::normalize_app_root_dir(&app_root_dir.into());
        Self {
            app_root_dir: normalized,
        }
    }

    /// Normalizes a candidate directory back to the immutable `app_root_dir` if it already points
    /// inside `<root>/global`, `<root>/accounts/<slug>`, or `<root>/cache`.
    pub fn normalize_app_root_dir(dir: &Path) -> PathBuf {
        let mut cur = dir.to_path_buf();
        if cur.file_name().and_then(|s| s.to_str()) == Some("cache") {
            if let Some(parent) = cur.parent() {
                cur = parent.to_path_buf();
            }
        }
        if cur.file_name().and_then(|s| s.to_str()) == Some("global") {
            if let Some(parent) = cur.parent() {
                return parent.to_path_buf();
            }
        }
        if let Some(parent) = cur.parent() {
            if parent.file_name().and_then(|s| s.to_str()) == Some("accounts") {
                if let Some(grandparent) = parent.parent() {
                    return grandparent.to_path_buf();
                }
            }
        }
        cur
    }

    pub fn app_root_dir(&self) -> &Path {
        &self.app_root_dir
    }

    pub fn global_dir(&self) -> PathBuf {
        self.app_root_dir.join("global")
    }

    pub fn accounts_root(&self) -> PathBuf {
        self.app_root_dir.join("accounts")
    }

    pub fn account_dir(&self, scope: &AccountScopeKey) -> PathBuf {
        self.accounts_root().join(&scope.slug)
    }

    pub fn registry_path(&self) -> PathBuf {
        self.global_dir().join(ACCOUNTS_REGISTRY_FILE)
    }

    pub fn migration_marker_path(&self) -> PathBuf {
        self.global_dir().join(MIGRATION_V2_MARKER_FILE)
    }

    pub fn ensure_global_dir(&self) -> PathBuf {
        let g = self.global_dir();
        let _ = fs::create_dir_all(&g);
        g
    }

    /// Detects the canonical `(server_url, user_id)` owner of any legacy root-level desktop data
    /// (from pre-isolation versions storing files directly in `<app_root_dir>`).
    /// Returns `None` if no authoritative owner can be proven — in which case legacy files are
    /// NEVER adopted into a new account.
    pub fn detect_legacy_root_owner(&self) -> Option<AccountScopeKey> {
        if let Some(legacy_sess) = ClientConfig::load_session_in_dir(&self.app_root_dir) {
            if legacy_sess.user_id > 0 && !legacy_sess.server_url.trim().is_empty() {
                return Some(AccountScopeKey::new(
                    &legacy_sess.server_url,
                    legacy_sess.user_id,
                ));
            }
        }
        let legacy_cache_db = self.app_root_dir.join("client_cache.db");
        if legacy_cache_db.is_file() {
            if let Ok(store) = gpui_telegram_client::LocalStore::open_with_dir(&self.app_root_dir) {
                if let Some((srv, uid)) = store.owner_scope() {
                    if uid > 0 && !srv.trim().is_empty() {
                        return Some(AccountScopeKey::new(&srv, uid));
                    }
                }
            }
        }
        None
    }

    fn has_legacy_root_artifacts(&self) -> bool {
        const PROBES: &[&str] = &[
            "openbot",
            "client_cache.db",
            "community.db",
            "media",
            "preferences.json",
            "settings",
            "openbot-page-rail-pins-v1.json",
            "openbot-chat-sidebar-v1.json",
            "tailnet_identity.json",
            "bot_browser",
            "local_fabushi",
        ];
        PROBES
            .iter()
            .any(|name| self.app_root_dir.join(name).exists())
    }

    /// Prepares the isolated directory `<app_root_dir>/accounts/<scope.slug>/`.
    ///
    /// If legacy root-level data exists from a pre-isolation release AND has not yet been
    /// migrated, it is migrated into `account_dir` **ONLY** when `detect_legacy_root_owner()`
    /// proves that the legacy root belongs to this exact `(server_url, user_id)`.
    /// A different account (`Account B`) NEVER receives or adopts legacy root files!
    pub fn prepare_account_dir(&self, scope: &AccountScopeKey) -> PathBuf {
        let acct_dir = self.account_dir(scope);
        let _ = fs::create_dir_all(&acct_dir);
        let _ = self.ensure_global_dir();

        let marker_path = self.migration_marker_path();
        if !marker_path.exists() && self.has_legacy_root_artifacts() {
            if let Some(legacy_owner) = self.detect_legacy_root_owner() {
                if legacy_owner == *scope {
                    self.migrate_legacy_root_into(&acct_dir, scope.user_id);
                    let marker = MigrationV2Marker {
                        version: 2,
                        migrated_owner_slug: Some(scope.slug.clone()),
                        migrated_at_ms: chrono::Utc::now().timestamp_millis(),
                    };
                    if let Ok(raw) = serde_json::to_string_pretty(&marker) {
                        let _ = write_atomic_file(&marker_path, raw.as_bytes(), false);
                    }
                }
            }
        }

        acct_dir
    }

    fn migrate_legacy_root_into(&self, dst_dir: &Path, user_id: u64) {
        let root = &self.app_root_dir;
        const FLAT_ITEMS: &[&str] = &[
            "openbot",
            "client_cache.db",
            "client_cache.db-wal",
            "client_cache.db-shm",
            "community.db",
            "community.db-wal",
            "community.db-shm",
            "media",
            "preferences.json",
            "settings",
            "settings0",
            "settings1",
            "proxies.json",
            "openbot-page-rail-pins-v1.json",
            "openbot-chat-sidebar-v1.json",
            "tailnet_identity.json",
        ];
        for name in FLAT_ITEMS {
            let src = root.join(name);
            let dst = dst_dir.join(name);
            if src.exists() && !dst.exists() {
                let _ = move_or_copy_entry(&src, &dst);
            }
        }
        let uid_str = user_id.to_string();
        for (parent_name, child_name) in [
            ("bot_browser", uid_str.as_str()),
            ("local_fabushi", uid_str.as_str()),
        ] {
            let src = root.join(parent_name).join(child_name);
            let dst = dst_dir.join(parent_name).join(child_name);
            if src.exists() && !dst.exists() {
                if let Some(p) = dst.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let _ = move_or_copy_entry(&src, &dst);
            }
        }
        let legacy_orca = root.join(format!("orca_u{user_id}"));
        let dst_orca = dst_dir.join("orca");
        if legacy_orca.exists() && !dst_orca.exists() {
            let _ = move_or_copy_entry(&legacy_orca, &dst_orca);
        }
        let legacy_coding = root.join("coding_hosts").join(format!("user_{user_id}"));
        let dst_coding = dst_dir.join("coding_hosts").join(format!("user_{user_id}"));
        if legacy_coding.exists() && !dst_coding.exists() {
            if let Some(p) = dst_coding.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = move_or_copy_entry(&legacy_coding, &dst_coding);
        }
    }

    pub fn load_registry(&self) -> AccountsRegistryFile {
        let path = self.registry_path();
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<AccountsRegistryFile>(&raw) {
                Ok(reg) => return reg,
                Err(parse_err) => {
                    let ts_ms = chrono::Utc::now().timestamp_millis();
                    let backup = path.with_extension(format!("json.corrupt.{ts_ms}"));
                    let quarantined = fs::rename(&path, &backup);
                    eprintln!(
                        "[FabushiDesktop][ERROR][account_isolation] P0: corrupt accounts_registry.json quarantined={} path={} backup={} error={parse_err}",
                        quarantined.is_ok(),
                        path.display(),
                        backup.display()
                    );
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][account_isolation] P0: failed to read accounts_registry.json path={} error={err}",
                    path.display()
                );
            }
        }
        AccountsRegistryFile {
            version: 1,
            active_scope_slug: None,
            accounts: Vec::new(),
        }
    }

    pub fn save_registry(&self, reg: &AccountsRegistryFile) -> std::io::Result<()> {
        self.ensure_global_dir();
        let mut normalized = reg.clone();
        if normalized.version == 0 {
            normalized.version = 1;
        }
        let payload = serde_json::to_string_pretty(&normalized)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_atomic_file(&self.registry_path(), payload.as_bytes(), true)
    }

    /// Loads the currently active session matching `expected_server_url` from `accounts_registry.json`,
    /// falling back to a legacy root `session.json` only when no registry exists yet.
    pub fn load_active_session(&self, expected_server_url: &str) -> Option<StoredSession> {
        let reg = self.load_registry();
        if let Some(ref active_slug) = reg.active_scope_slug {
            if let Some(entry) = reg.accounts.iter().find(|a| a.scope_slug == *active_slug) {
                if !entry.token.trim().is_empty()
                    && entry.user_id > 0
                    && ClientConfig::server_urls_match(&entry.server_url, expected_server_url)
                {
                    return Some(entry.to_stored_session());
                }
            }
        }
        if !self.registry_path().exists() {
            if let Some(legacy) = ClientConfig::load_session_in_dir(&self.app_root_dir) {
                if !legacy.token.trim().is_empty()
                    && legacy.user_id > 0
                    && ClientConfig::server_urls_match(&legacy.server_url, expected_server_url)
                {
                    return Some(legacy);
                }
            }
        }
        None
    }

    /// Persists `session` as the active account in `global/accounts_registry.json` and inside the
    /// account's own isolated `session.json`, removing any stale legacy root `session.json`.
    pub fn save_active_session(
        &self,
        session: &StoredSession,
        display_name: Option<&str>,
    ) -> AccountScopeKey {
        let scope = AccountScopeKey::new(&session.server_url, session.user_id);
        let acct_dir = self.prepare_account_dir(&scope);
        if let Err(err) = ClientConfig::save_session_in_dir(&acct_dir, session) {
            eprintln!(
                "[FabushiDesktop][ERROR][account_isolation] P0: failed to persist isolated account session.json scope={} dir={} error={err}",
                scope.slug,
                acct_dir.display()
            );
        }
        ClientConfig::clear_session_in_dir(&self.app_root_dir);

        let entry = PersistedAccountEntry::from_stored(session, display_name);
        let mut reg = self.load_registry();
        reg.version = 1;
        if let Some(existing) = reg
            .accounts
            .iter_mut()
            .find(|a| a.scope_slug == entry.scope_slug)
        {
            *existing = entry;
        } else {
            reg.accounts.push(entry);
        }
        reg.active_scope_slug = Some(scope.slug.clone());
        if let Err(err) = self.save_registry(&reg) {
            eprintln!(
                "[FabushiDesktop][ERROR][account_isolation] P0: failed to persist accounts_registry.json on save_active_session scope={} path={} error={err}",
                scope.slug,
                self.registry_path().display()
            );
        }
        scope
    }

    /// Removes the specified account's persisted credentials (used on explicit Logout) while
    /// preserving any other saved accounts in `accounts_registry.json`.
    pub fn remove_account_session(&self, scope: &AccountScopeKey) {
        let acct_dir = self.account_dir(scope);
        ClientConfig::clear_session_in_dir(&acct_dir);
        ClientConfig::clear_session_in_dir(&self.app_root_dir);

        let mut reg = self.load_registry();
        reg.accounts.retain(|a| a.scope_slug != scope.slug);
        if reg.active_scope_slug.as_deref() == Some(scope.slug.as_str()) {
            reg.active_scope_slug = None;
        }
        if let Err(err) = self.save_registry(&reg) {
            eprintln!(
                "[FabushiDesktop][ERROR][account_isolation] P0: failed to persist accounts_registry.json on remove_account_session scope={} path={} error={err}",
                scope.slug,
                self.registry_path().display()
            );
        }
    }

    /// Clears only the active account pointer (used when clicking "Add Account") so the outgoing
    /// account stays available in `accounts_registry.json` for instant `SwitchAccount`.
    pub fn deactivate_active_account(&self) {
        ClientConfig::clear_session_in_dir(&self.app_root_dir);
        let mut reg = self.load_registry();
        reg.active_scope_slug = None;
        if let Err(err) = self.save_registry(&reg) {
            eprintln!(
                "[FabushiDesktop][ERROR][account_isolation] P0: failed to persist accounts_registry.json on deactivate_active_account path={} error={err}",
                self.registry_path().display()
            );
        }
    }

    pub fn list_saved_accounts_for_server(&self, server_url: &str) -> Vec<PersistedAccountEntry> {
        let reg = self.load_registry();
        reg.accounts
            .into_iter()
            .filter(|a| {
                a.user_id > 0
                    && !a.token.trim().is_empty()
                    && ClientConfig::server_urls_match(&a.server_url, server_url)
            })
            .collect()
    }

    pub fn find_saved_account(
        &self,
        server_url: &str,
        user_id: u64,
    ) -> Option<PersistedAccountEntry> {
        let scope = AccountScopeKey::new(server_url, user_id);
        let reg = self.load_registry();
        reg.accounts
            .into_iter()
            .find(|a| a.scope_slug == scope.slug && !a.token.trim().is_empty())
    }
}

fn write_atomic_file(target: &Path, bytes: &[u8], secret_0600: bool) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.{}.{}.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file"),
        std::process::id(),
        seq
    );
    let tmp_path = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if secret_0600 {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        if secret_0600 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        eprintln!(
            "[FabushiDesktop][ERROR][account_isolation] P0: atomic file write failed target={} secret_0600={secret_0600} error={err}",
            target.display()
        );
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn move_or_copy_entry(src: &Path, dst: &Path) -> std::io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        copy_dir_recursive(src, dst)?;
        if let Err(err) = fs::remove_dir_all(src) {
            eprintln!(
                "[FabushiDesktop][WARN][account_isolation] legacy directory copied but failed to remove original src={} dst={} error={err}",
                src.display(),
                dst.display()
            );
        }
    } else if src.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
        if let Err(err) = fs::remove_file(src) {
            eprintln!(
                "[FabushiDesktop][WARN][account_isolation] legacy file copied but failed to remove original src={} dst={} error={err}",
                src.display(),
                dst.display()
            );
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir_recursive(&s, &d)?;
        } else if s.is_file() {
            fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod persistence_hardening_tests {
    use super::*;

    #[test]
    fn corrupt_accounts_registry_is_quarantined_instead_of_silently_lost() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = AccountStorageLayout::new(dir.path());
        layout.ensure_global_dir();
        let reg_path = layout.registry_path();
        let corrupt = b"{ invalid accounts registry json";
        fs::write(&reg_path, corrupt).expect("write corrupt registry");

        let loaded = layout.load_registry();
        assert!(loaded.accounts.is_empty());
        assert!(
            !reg_path.exists(),
            "corrupt registry should be atomically moved to a .corrupt backup"
        );
        let backups: Vec<PathBuf> = fs::read_dir(layout.global_dir())
            .expect("read global dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("accounts_registry.json.corrupt."))
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).expect("read backup"), corrupt);
    }

    #[cfg(unix)]
    #[test]
    fn save_registry_enforces_0600_mode_atomically() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let layout = AccountStorageLayout::new(dir.path());
        layout
            .save_registry(&AccountsRegistryFile::default())
            .expect("save registry");
        let mode = fs::metadata(layout.registry_path())
            .expect("stat registry")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
