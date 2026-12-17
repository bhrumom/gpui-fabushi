//! Isolated per-profile CEF 156 sidecar host pool (`CefEngineHostPool`).
//!
//! Each fingerprint profile runs inside its own dedicated [`CefEngineHost`] spawned with
//! `FABUSHI_BROWSER_PROFILE=<data_dir>/fingerprint-profiles/<safe_slug>` and `--lang <locale>`,
//! guaranteeing independent cookie jars, IndexedDB, LocalStorage, TLS session caches, and
//! NetworkService instances while sharing the single installed CEF engine bundle under `engine_root`.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use browser_policy::FingerprintProfileSpec;
use parking_lot::Mutex;

use crate::engine::host::{CefEngineHost, DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL};
use crate::engine::protocol::RemoteProxyConfig;
use crate::fingerprint_profiles::{FINGERPRINT_PROFILES_DIR_NAME, sanitize_profile_slug};
use crate::types::BotBrowserError;

/// Default LRU cap on concurrently live per-profile CEF sidecar hosts.
pub const DEFAULT_MAX_CONCURRENT_PROFILE_HOSTS: usize = 6;

struct PoolEntry {
    profile_dir: PathBuf,
    host: Arc<CefEngineHost>,
    last_accessed: Instant,
}

/// Thread-safe LRU pool of dedicated per-profile [`CefEngineHost`] instances.
pub struct CefEngineHostPool {
    data_dir: PathBuf,
    engine_root: PathBuf,
    max_concurrent_hosts: usize,
    idle_ttl: Duration,
    host_passkeys: AtomicBool,
    host_file_dialogs: AtomicBool,
    entries: Mutex<HashMap<String, PoolEntry>>,
}

impl fmt::Debug for CefEngineHostPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CefEngineHostPool")
            .field("data_dir", &self.data_dir)
            .field("engine_root", &self.engine_root)
            .field("max_concurrent_hosts", &self.max_concurrent_hosts)
            .field("idle_ttl", &self.idle_ttl)
            .field("host_passkeys", &self.host_passkeys.load(Ordering::Relaxed))
            .field(
                "host_file_dialogs",
                &self.host_file_dialogs.load(Ordering::Relaxed),
            )
            .field("active_hosts", &self.len())
            .finish()
    }
}

impl Drop for CefEngineHostPool {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

impl CefEngineHostPool {
    /// Creates a host pool with default LRU cap (`6`) and `DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL`.
    pub fn new(data_dir: impl AsRef<Path>, engine_root: impl AsRef<Path>) -> Self {
        Self::with_limits(
            data_dir,
            engine_root,
            DEFAULT_MAX_CONCURRENT_PROFILE_HOSTS,
            DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL,
        )
    }

    /// Creates a host pool with explicit LRU capacity (`>= 1`) and idle sidecar shutdown TTL.
    pub fn with_limits(
        data_dir: impl AsRef<Path>,
        engine_root: impl AsRef<Path>,
        max_concurrent_hosts: usize,
        idle_ttl: Duration,
    ) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            engine_root: engine_root.as_ref().to_path_buf(),
            max_concurrent_hosts: max_concurrent_hosts.max(1),
            idle_ttl,
            host_passkeys: AtomicBool::new(false),
            host_file_dialogs: AtomicBool::new(false),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Configures whether the desktop host can natively fulfill macOS WebAuthn / Passkey
    /// requests across all current and future pooled per-profile CEF hosts.
    pub fn set_host_passkeys(&self, enabled: bool) {
        self.host_passkeys.store(enabled, Ordering::Release);
        let hosts: Vec<Arc<CefEngineHost>> = self
            .entries
            .lock()
            .values()
            .map(|e| Arc::clone(&e.host))
            .collect();
        for h in hosts {
            h.set_host_passkeys(enabled);
        }
    }

    pub fn host_passkeys(&self) -> bool {
        self.host_passkeys.load(Ordering::Acquire)
    }

    /// Configures whether the desktop host presents native OS file open/save dialogs on behalf of
    /// all current and future pooled per-profile CEF hosts (`Hello.host_file_dialogs`).
    pub fn set_host_file_dialogs(&self, enabled: bool) {
        self.host_file_dialogs.store(enabled, Ordering::Release);
        let hosts: Vec<Arc<CefEngineHost>> = self
            .entries
            .lock()
            .values()
            .map(|e| Arc::clone(&e.host))
            .collect();
        for h in hosts {
            h.set_host_file_dialogs(enabled);
        }
    }

    pub fn host_file_dialogs(&self) -> bool {
        self.host_file_dialogs.load(Ordering::Acquire)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn engine_root(&self) -> &Path {
        &self.engine_root
    }

    pub fn max_concurrent_hosts(&self) -> usize {
        self.max_concurrent_hosts
    }

    pub fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }

    /// Canonical isolated profile directory: `<data_dir>/fingerprint-profiles/<safe_slug>`.
    pub fn profile_dir_for(&self, profile_id: &str) -> PathBuf {
        self.data_dir
            .join(FINGERPRINT_PROFILES_DIR_NAME)
            .join(sanitize_profile_slug(profile_id))
    }

    /// Returns an already-cached host for `profile_id` without spawning a new entry.
    pub fn get_host(&self, profile_id: &str) -> Option<Arc<CefEngineHost>> {
        let pid = profile_id.trim();
        let mut guard = self.entries.lock();
        let entry = guard.get_mut(pid)?;
        entry.last_accessed = Instant::now();
        Some(Arc::clone(&entry.host))
    }

    /// Returns the dedicated [`CefEngineHost`] for `profile_id`, creating one if absent and
    /// enforcing the LRU concurrency cap (evicting idle hosts first).
    pub fn get_or_create_host(
        &self,
        profile_id: &str,
        locale: &str,
    ) -> Result<Arc<CefEngineHost>, BotBrowserError> {
        let pid = profile_id.trim();
        if pid.is_empty()
            || pid.contains('/')
            || pid.contains('\\')
            || pid.contains("..")
            || pid.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(BotBrowserError::Storage(format!(
                "invalid fingerprint profile_id `{profile_id}` for host pool"
            )));
        }

        let evicted_hosts: Vec<Arc<CefEngineHost>>;
        let host = {
            let mut guard = self.entries.lock();
            if let Some(existing) = guard.get_mut(pid) {
                existing.last_accessed = Instant::now();
                let trimmed_locale = locale.trim();
                if !trimmed_locale.is_empty() {
                    existing.host.set_locale(trimmed_locale);
                }
                return Ok(Arc::clone(&existing.host));
            }

            let mut to_evict = Vec::new();
            while guard.len() >= self.max_concurrent_hosts {
                // Prefer evicting the least-recently-used idle host (0 open tabs), then oldest overall.
                let victim_key = guard
                    .iter()
                    .filter(|(_, e)| e.host.tab_count() == 0)
                    .min_by_key(|(_, e)| e.last_accessed)
                    .or_else(|| guard.iter().min_by_key(|(_, e)| e.last_accessed))
                    .map(|(k, _)| k.clone());
                match victim_key {
                    Some(k) => {
                        if let Some(removed) = guard.remove(&k) {
                            to_evict.push(removed.host);
                        }
                    }
                    None => break,
                }
            }
            evicted_hosts = to_evict;

            let profile_dir = self.profile_dir_for(pid);
            let created = CefEngineHost::new_for_profile(
                &self.data_dir,
                &self.engine_root,
                &profile_dir,
                locale,
            );
            created.set_cookie_partition(Some(format!("profile:{pid}")), pid);
            created.set_profile_store_base_dir(Some(self.data_dir.clone()));
            created.set_host_passkeys(self.host_passkeys.load(Ordering::Acquire));
            created.set_host_file_dialogs(self.host_file_dialogs.load(Ordering::Acquire));
            guard.insert(
                pid.to_owned(),
                PoolEntry {
                    profile_dir,
                    host: Arc::clone(&created),
                    last_accessed: Instant::now(),
                },
            );
            created
        };

        // Shut down evicted sidecars strictly outside the pool lock.
        for evicted in evicted_hosts {
            evicted.shutdown();
        }
        Ok(host)
    }

    /// Returns all currently cached fingerprint `profile_id`s in the host pool.
    pub fn active_profile_ids(&self) -> Vec<String> {
        self.entries.lock().keys().cloned().collect()
    }

    /// Stages cloud-synced cookies onto a cached fingerprint profile host (if present) so they
    /// inject into its `profile:<id>` partition before the first tab opens upon `Ready`.
    pub fn queue_synced_cookies_for_profile(
        &self,
        profile_id: &str,
        cookies: Vec<crate::engine::protocol::WireCookie>,
    ) -> bool {
        if let Some(host) = self.get_host(profile_id) {
            host.queue_synced_cookies(cookies);
            true
        } else {
            false
        }
    }

    /// Rotates or suspends (`None`, fail-closed) the active loopback proxy for `profile_id`.
    pub fn set_profile_proxy(&self, profile_id: &str, proxy: Option<RemoteProxyConfig>) {
        if let Some(host) = self.get_host(profile_id) {
            host.set_profile_proxy(profile_id, proxy);
        }
    }

    /// Pushes a live [`FingerprintProfileSpec`] update to every open tab on `profile_id`'s host.
    pub fn update_profile_fingerprint(
        &self,
        profile_id: &str,
        fingerprint: &FingerprintProfileSpec,
    ) {
        if let Some(host) = self.get_host(profile_id) {
            if !fingerprint.locale_geo.locale.trim().is_empty() {
                host.set_locale(&fingerprint.locale_geo.locale);
            }
            for tab_id in host.tab_ids_for_profile(profile_id) {
                host.update_tab_fingerprint(tab_id, fingerprint.clone());
            }
        }
    }

    /// Arms the automatic idle sidecar shutdown timer for `profile_id` when no tabs remain open.
    pub fn schedule_idle_shutdown_if_empty(&self, profile_id: &str) {
        if let Some(host) = self.get_host(profile_id) {
            host.schedule_idle_shutdown_with_ttl(self.idle_ttl);
        }
    }

    /// Shuts down and removes the dedicated CEF sidecar host for `profile_id`.
    pub fn shutdown_profile(&self, profile_id: &str) -> bool {
        let removed = self.entries.lock().remove(profile_id.trim());
        if let Some(entry) = removed {
            let _ = &entry.profile_dir;
            entry.host.shutdown();
            true
        } else {
            false
        }
    }

    /// Shuts down and removes every pooled per-profile CEF sidecar host.
    pub fn shutdown_all(&self) {
        let drained: Vec<PoolEntry> = {
            let mut guard = self.entries.lock();
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            entry.host.shutdown();
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.lock().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_pool_propagates_host_passkeys_flag_to_existing_and_new_hosts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pool = CefEngineHostPool::new(tmp.path().join("data"), tmp.path().join("engine"));
        assert!(!pool.host_passkeys());

        let h1 = pool
            .get_or_create_host("fp_alpha", "en-US")
            .expect("create alpha host");
        pool.set_host_passkeys(true);
        pool.set_host_file_dialogs(true);
        assert!(pool.host_passkeys());
        assert!(pool.host_file_dialogs());
        assert!(h1.host_file_dialogs());

        let h2 = pool
            .get_or_create_host("fp_beta", "zh-CN")
            .expect("create beta host");
        assert_eq!(pool.len(), 2);
        assert!(h2.host_file_dialogs());

        // Toggle back to false and verify pool tracks the change cleanly without panicking.
        pool.set_host_passkeys(false);
        pool.set_host_file_dialogs(false);
        assert!(!pool.host_passkeys());
        assert!(!pool.host_file_dialogs());
        assert!(!h1.host_file_dialogs());
        assert!(!h2.host_file_dialogs());

        drop(h1);
        drop(h2);
        pool.shutdown_all();
    }

    #[test]
    fn host_pool_sets_profile_cookie_partition_and_dedups_staged_cookies() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pool = CefEngineHostPool::new(tmp.path().join("data"), tmp.path().join("engine"));

        let h1 = pool
            .get_or_create_host("fp_shop_1", "zh-CN")
            .expect("create shop 1 host");
        assert_eq!(h1.cookie_partition().as_deref(), Some("profile:fp_shop_1"));
        assert_eq!(pool.active_profile_ids(), vec!["fp_shop_1".to_string()]);

        let c1 = crate::types::BrowserCookie {
            name: "slave_sid".to_string(),
            value: "v1".to_string(),
            domain: "mp.weixin.qq.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some(crate::types::SameSitePolicy::Lax),
            expires: Some(2_000_000_000),
            host_only: true,
            session: false,
        };
        let mut c1_newer = c1.clone();
        c1_newer.value = "v2".to_string();

        let wire = crate::browser_sync::browser_cookies_to_wire_cookies(&[c1, c1_newer]);
        assert!(pool.queue_synced_cookies_for_profile("fp_shop_1", wire));
        assert_eq!(h1.staged_synced_cookie_count(), 1);
        assert!(!pool.queue_synced_cookies_for_profile("nonexistent_fp", Vec::new()));

        drop(h1);
        pool.shutdown_all();
    }
}
