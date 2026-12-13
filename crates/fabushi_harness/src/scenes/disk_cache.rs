//! Bounded persistent local disk cache for Swipe Feed `.fapp` archives and streamed scene assets.
//!
//! Stores verified payloads under `~/.fabushi/cache/scenes/` (resolved strictly via
//! [`crate::brand::BrandConfigPaths`], never legacy directories), keyed by
//! `(app_id, version, etag/sha256)` with:
//! - Hard total disk budget (`256 MiB` default) enforced via deterministic LRU eviction on write
//! - Crash-safe atomic temp-file + rename writes via [`crate::atomic_io::write_file_atomic`]
//! - Constant-time SHA-256 verification on read (auto-healing corrupt/truncated blobs)
//! - Non-blocking async APIs executing **all** filesystem I/O on `tokio::task::spawn_blocking`

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::apps::package::{sha256_hex, verify_bytes_sha256_ct};
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

/// Default hard total size cap for the persistent scene disk cache (`256 MiB`).
pub const DEFAULT_SCENE_DISK_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Default maximum number of cached scene/package entries tracked on disk.
pub const DEFAULT_SCENE_DISK_CACHE_MAX_ENTRIES: usize = 512;
/// Hard ceiling for any single cached entry (`64 MiB`, matching `MAX_FAPP_COMPRESSED_BYTES`).
pub const MAX_SCENE_DISK_CACHE_ENTRY_BYTES: usize = 64 * 1024 * 1024;
const MAX_INDEX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const INDEX_SCHEMA_VERSION: u32 = 1;

/// Lookup key identifying a cached `.fapp` archive or streamed scene asset on disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SceneDiskCacheKey {
    pub app_id: String,
    pub version: String,
    /// Content validator (`etag` or lowercase hex `sha256`, optionally suffixed with asset path).
    pub validator: String,
}

impl SceneDiskCacheKey {
    pub fn new(
        app_id: impl AsRef<str>,
        version: impl AsRef<str>,
        validator: impl AsRef<str>,
    ) -> Self {
        Self {
            app_id: app_id.as_ref().trim().to_ascii_lowercase(),
            version: version.as_ref().trim().to_string(),
            validator: validator.as_ref().trim().to_string(),
        }
    }

    /// Computes a collision-resistant, path-traversal-proof 64-hex filename stem for this key.
    pub fn storage_hash(&self) -> String {
        let mut raw =
            String::with_capacity(self.app_id.len() + self.version.len() + self.validator.len() + 2);
        raw.push_str(&self.app_id);
        raw.push('\0');
        raw.push_str(&self.version);
        raw.push('\0');
        raw.push_str(&self.validator);
        sha256_hex(raw.as_bytes())
    }
}

/// Persisted metadata for a single cached blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneDiskCacheMeta {
    pub app_id: String,
    pub version: String,
    pub validator: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    pub size_bytes: u64,
    pub last_accessed_ms: u64,
}

/// Verified cached entry returned by [`SceneDiskCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneDiskCacheEntry {
    pub meta: SceneDiskCacheMeta,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SceneDiskCacheIndex {
    schema_version: u32,
    entries: HashMap<String, SceneDiskCacheMeta>,
}

struct SceneDiskCacheInner {
    root_dir: PathBuf,
    max_bytes: u64,
    max_entries: usize,
    io_lock: Mutex<()>,
    access_clock: AtomicU64,
}

/// Thread-safe, bounded persistent disk cache for `.fapp` archives and scene stream assets.
///
/// All filesystem reads, writes, atomic renames, and LRU evictions run exclusively inside
/// `tokio::task::spawn_blocking` so async Tokio workers and UI threads are never blocked.
#[derive(Clone)]
pub struct SceneDiskCache {
    inner: Arc<SceneDiskCacheInner>,
}

impl std::fmt::Debug for SceneDiskCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneDiskCache")
            .field("root_dir", &self.inner.root_dir)
            .field("max_bytes", &self.inner.max_bytes)
            .field("max_entries", &self.inner.max_entries)
            .finish()
    }
}

impl SceneDiskCache {
    /// Resolves the canonical brand cache directory (`~/.fabushi/cache/scenes` or
    /// `$FABUSHI_CONFIG_DIR/cache/scenes`). Never writes into legacy directories.
    pub fn default_cache_dir() -> Option<PathBuf> {
        BrandConfigPaths::detect().map(|paths| paths.primary_file_for_write("cache/scenes"))
    }

    /// Opens the default bounded `256 MiB` disk cache under [`Self::default_cache_dir`].
    pub fn open_default() -> Option<Self> {
        Self::default_cache_dir().map(|dir| {
            Self::new(
                dir,
                DEFAULT_SCENE_DISK_CACHE_MAX_BYTES,
                DEFAULT_SCENE_DISK_CACHE_MAX_ENTRIES,
            )
        })
    }

    /// Creates a bounded persistent scene cache rooted at `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>, max_bytes: u64, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(SceneDiskCacheInner {
                root_dir: root_dir.into(),
                max_bytes: max_bytes.max(1024),
                max_entries: max_entries.max(1),
                io_lock: Mutex::new(()),
                access_clock: AtomicU64::new(0),
            }),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.inner.root_dir
    }

    pub fn max_bytes(&self) -> u64 {
        self.inner.max_bytes
    }

    /// Looks up a cached entry by exact `(app_id, version, validator)` key off the async executor.
    pub async fn get(&self, key: SceneDiskCacheKey) -> Result<Option<SceneDiskCacheEntry>, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache get join error: {e}"))?
    }

    /// Looks up the most recently accessed entry for `(app_id, version, rel_path)` off the async
    /// executor (useful for retrieving a stored `ETag` for `If-None-Match` revalidation).
    pub async fn get_by_app_version(
        &self,
        app_id: String,
        version: String,
        rel_path: Option<String>,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.get_by_app_version_sync(&app_id, &version, rel_path.as_deref())
        })
        .await
        .map_err(|e| format!("scene disk cache lookup join error: {e}"))?
    }

    /// Atomically persists `bytes` under `key` and enforces the bounded LRU size/entry caps
    /// inside `tokio::task::spawn_blocking`.
    pub async fn put(
        &self,
        key: SceneDiskCacheKey,
        bytes: Vec<u8>,
        etag: Option<String>,
        content_type: Option<String>,
        rel_path: Option<String>,
    ) -> Result<SceneDiskCacheMeta, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.put_sync(&key, &bytes, etag, content_type, rel_path)
        })
        .await
        .map_err(|e| format!("scene disk cache put join error: {e}"))?
    }

    /// Refreshes the LRU timestamp of an existing valid cache entry (e.g. after HTTP `304`).
    pub async fn touch(&self, key: SceneDiskCacheKey) -> Result<bool, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.touch_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache touch join error: {e}"))?
    }

    /// Removes a cached entry and its backing blob from disk off the async executor.
    pub async fn remove(&self, key: SceneDiskCacheKey) -> Result<bool, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.remove_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache remove join error: {e}"))?
    }

    /// Returns total bytes tracked across all live entries in the cache index.
    pub async fn total_bytes(&self) -> Result<u64, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = this.inner.io_lock.lock();
            let index = this.load_index_locked();
            Ok::<u64, String>(Self::index_total_bytes(&index))
        })
        .await
        .map_err(|e| format!("scene disk cache stats join error: {e}"))?
    }

    /// Returns the number of live entries tracked in the cache index.
    pub async fn entry_count(&self) -> Result<usize, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = this.inner.io_lock.lock();
            Ok::<usize, String>(this.load_index_locked().entries.len())
        })
        .await
        .map_err(|e| format!("scene disk cache count join error: {e}"))?
    }

    fn index_path(&self) -> PathBuf {
        self.inner.root_dir.join("index.json")
    }

    fn blob_path(&self, storage_hash: &str) -> PathBuf {
        self.inner
            .root_dir
            .join("blobs")
            .join(format!("{storage_hash}.bin"))
    }

    fn next_access_ms(&self) -> u64 {
        let wall_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut prev = self.inner.access_clock.load(Ordering::Relaxed);
        loop {
            let next = prev.max(wall_ms).saturating_add(1);
            match self.inner.access_clock.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    fn index_total_bytes(index: &SceneDiskCacheIndex) -> u64 {
        index
            .entries
            .values()
            .fold(0u64, |acc, m| acc.saturating_add(m.size_bytes))
    }

    fn load_index_locked(&self) -> SceneDiskCacheIndex {
        let path = self.index_path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return SceneDiskCacheIndex {
                schema_version: INDEX_SCHEMA_VERSION,
                entries: HashMap::new(),
            };
        };
        if !meta.file_type().is_file() || meta.len() > MAX_INDEX_FILE_BYTES {
            return SceneDiskCacheIndex {
                schema_version: INDEX_SCHEMA_VERSION,
                entries: HashMap::new(),
            };
        }
        match fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<SceneDiskCacheIndex>(&raw).ok())
        {
            Some(mut parsed) if parsed.schema_version == INDEX_SCHEMA_VERSION => {
                if let Some(max_ts) = parsed.entries.values().map(|e| e.last_accessed_ms).max() {
                    let _ = self
                        .inner
                        .access_clock
                        .fetch_max(max_ts, Ordering::AcqRel);
                }
                parsed
                    .entries
                    .retain(|k, _| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()));
                parsed
            }
            _ => SceneDiskCacheIndex {
                schema_version: INDEX_SCHEMA_VERSION,
                entries: HashMap::new(),
            },
        }
    }

    fn save_index_locked(&self, index: &SceneDiskCacheIndex) -> Result<(), String> {
        let payload = serde_json::to_vec(index)
            .map_err(|e| format!("failed serializing scene disk cache index: {e}"))?;
        write_file_atomic(&self.index_path(), &payload, false)
            .map_err(|e| format!("failed atomically saving scene disk cache index: {e}"))
    }

    fn read_verified_blob_locked(
        &self,
        index: &mut SceneDiskCacheIndex,
        storage_hash: &str,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        let Some(existing_meta) = index.entries.get(storage_hash).cloned() else {
            return Ok(None);
        };
        let path = self.blob_path(storage_hash);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() && m.len() <= MAX_SCENE_DISK_CACHE_ENTRY_BYTES as u64 => {
                m
            }
            _ => {
                index.entries.remove(storage_hash);
                let _ = self.save_index_locked(index);
                return Ok(None);
            }
        };
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                index.entries.remove(storage_hash);
                let _ = self.save_index_locked(index);
                return Ok(None);
            }
            Err(err) => {
                return Err(format!("failed reading scene cache blob: {err}"));
            }
        };
        if bytes.len() as u64 != meta.len() || !verify_bytes_sha256_ct(&bytes, &existing_meta.sha256)
        {
            // Self-heal corrupted or truncated cache blob fail-closed.
            let _ = fs::remove_file(&path);
            index.entries.remove(storage_hash);
            let _ = self.save_index_locked(index);
            return Ok(None);
        }

        let access_ms = self.next_access_ms();
        let mut updated_meta = existing_meta;
        updated_meta.last_accessed_ms = access_ms;
        index
            .entries
            .insert(storage_hash.to_string(), updated_meta.clone());
        let _ = self.save_index_locked(index);

        Ok(Some(SceneDiskCacheEntry {
            meta: updated_meta,
            bytes,
        }))
    }

    fn get_sync(&self, key: &SceneDiskCacheKey) -> Result<Option<SceneDiskCacheEntry>, String> {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty() {
            return Ok(None);
        }
        let storage_hash = key.storage_hash();
        let _guard = self.inner.io_lock.lock();
        let mut index = self.load_index_locked();
        self.read_verified_blob_locked(&mut index, &storage_hash)
    }

    fn get_by_app_version_sync(
        &self,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        let clean_app = app_id.trim().to_ascii_lowercase();
        let clean_ver = version.trim();
        let clean_rel = rel_path.map(str::trim).filter(|s| !s.is_empty());
        if clean_app.is_empty() || clean_ver.is_empty() {
            return Ok(None);
        }
        let _guard = self.inner.io_lock.lock();
        let mut index = self.load_index_locked();
        let best_hash = index
            .entries
            .iter()
            .filter(|(_, m)| {
                m.app_id.eq_ignore_ascii_case(&clean_app)
                    && m.version == clean_ver
                    && m.rel_path.as_deref() == clean_rel
            })
            .max_by_key(|(_, m)| m.last_accessed_ms)
            .map(|(k, _)| k.clone());
        let Some(hash) = best_hash else {
            return Ok(None);
        };
        self.read_verified_blob_locked(&mut index, &hash)
    }

    fn put_sync(
        &self,
        key: &SceneDiskCacheKey,
        bytes: &[u8],
        etag: Option<String>,
        content_type: Option<String>,
        rel_path: Option<String>,
    ) -> Result<SceneDiskCacheMeta, String> {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty() {
            return Err("scene disk cache key requires non-empty app_id and version".to_string());
        }
        if bytes.is_empty() || bytes.len() > MAX_SCENE_DISK_CACHE_ENTRY_BYTES {
            return Err(format!(
                "scene disk cache payload size {} is empty or exceeds {} bytes",
                bytes.len(),
                MAX_SCENE_DISK_CACHE_ENTRY_BYTES
            ));
        }
        let size_bytes = bytes.len() as u64;
        if size_bytes > self.inner.max_bytes {
            return Err(format!(
                "scene disk cache payload ({size_bytes} bytes) exceeds cache budget ({} bytes)",
                self.inner.max_bytes
            ));
        }

        let storage_hash = key.storage_hash();
        let sha256 = sha256_hex(bytes);
        let blob_path = self.blob_path(&storage_hash);

        let _guard = self.inner.io_lock.lock();
        write_file_atomic(&blob_path, bytes, false)
            .map_err(|e| format!("failed atomically writing scene cache blob: {e}"))?;

        let mut index = self.load_index_locked();
        let access_ms = self.next_access_ms();
        let meta = SceneDiskCacheMeta {
            app_id: key.app_id.clone(),
            version: key.version.clone(),
            validator: key.validator.clone(),
            sha256,
            etag: etag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            content_type: content_type
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            rel_path: rel_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            size_bytes,
            last_accessed_ms: access_ms,
        };
        index.entries.insert(storage_hash.clone(), meta.clone());

        // Enforce strict total size and entry count caps via deterministic LRU eviction.
        while index.entries.len() > self.inner.max_entries
            || Self::index_total_bytes(&index) > self.inner.max_bytes
        {
            let Some(victim_hash) = index
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != storage_hash.as_str())
                .min_by(|(ka, ma), (kb, mb)| {
                    ma.last_accessed_ms
                        .cmp(&mb.last_accessed_ms)
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            index.entries.remove(&victim_hash);
            let _ = fs::remove_file(self.blob_path(&victim_hash));
        }

        self.save_index_locked(&index)?;
        Ok(meta)
    }

    fn touch_sync(&self, key: &SceneDiskCacheKey) -> Result<bool, String> {
        let storage_hash = key.storage_hash();
        let _guard = self.inner.io_lock.lock();
        let mut index = self.load_index_locked();
        if !index.entries.contains_key(&storage_hash) {
            return Ok(false);
        }
        if !fs::symlink_metadata(self.blob_path(&storage_hash))
            .is_ok_and(|m| m.file_type().is_file())
        {
            index.entries.remove(&storage_hash);
            let _ = self.save_index_locked(&index);
            return Ok(false);
        }
        if let Some(entry) = index.entries.get_mut(&storage_hash) {
            entry.last_accessed_ms = self.next_access_ms();
        }
        self.save_index_locked(&index)?;
        Ok(true)
    }

    fn remove_sync(&self, key: &SceneDiskCacheKey) -> Result<bool, String> {
        let storage_hash = key.storage_hash();
        let _guard = self.inner.io_lock.lock();
        let mut index = self.load_index_locked();
        let existed = index.entries.remove(&storage_hash).is_some();
        let _ = fs::remove_file(self.blob_path(&storage_hash));
        if existed {
            self.save_index_locked(&index)?;
        }
        Ok(existed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_cache_dir_resolves_under_canonical_fabushi_root() {
        let paths = BrandConfigPaths::for_home("/tmp/fake-home");
        let dir = paths.primary_file_for_write("cache/scenes");
        assert!(dir.ends_with(".fabushi/cache/scenes"));
        assert!(!dir.to_string_lossy().contains(".openbot"));
        assert!(!dir.to_string_lossy().contains(".hermes"));
    }

    #[tokio::test]
    async fn disk_cache_persists_atomically_enforces_lru_cap_and_heals_corruption() {
        let tmp = TempDir::new().expect("tempdir");
        // Budget: 2560 bytes -> fits at most two 1024-byte payloads.
        let cache = SceneDiskCache::new(tmp.path().join("scenes"), 2560, 16);

        let k1 = SceneDiskCacheKey::new("com.fabushi.one", "1.0.0", "etag-1");
        let k2 = SceneDiskCacheKey::new("com.fabushi.two", "1.0.0", "etag-2");
        let k3 = SceneDiskCacheKey::new("com.fabushi.three", "1.0.0", "etag-3");

        let p1 = vec![b'A'; 1024];
        let p2 = vec![b'B'; 1024];
        let p3 = vec![b'C'; 1024];

        cache
            .put(k1.clone(), p1.clone(), Some("\"etag-1\"".into()), None, None)
            .await
            .expect("put k1");
        cache
            .put(k2.clone(), p2.clone(), Some("\"etag-2\"".into()), None, None)
            .await
            .expect("put k2");
        assert_eq!(cache.total_bytes().await.unwrap(), 2048);

        // Read k1 so k2 becomes the least-recently-used entry.
        let hit1 = cache.get(k1.clone()).await.unwrap().expect("k1 hit");
        assert_eq!(hit1.bytes, p1);
        assert_eq!(hit1.meta.etag.as_deref(), Some("\"etag-1\""));

        // Inserting k3 pushes total to 3072 > 2560 -> k2 MUST be evicted, k1 & k3 retained.
        cache
            .put(k3.clone(), p3.clone(), Some("\"etag-3\"".into()), None, None)
            .await
            .expect("put k3");
        assert_eq!(cache.total_bytes().await.unwrap(), 2048);
        assert_eq!(cache.entry_count().await.unwrap(), 2);
        assert!(cache.get(k2.clone()).await.unwrap().is_none());
        assert_eq!(cache.get(k1.clone()).await.unwrap().unwrap().bytes, p1);
        assert_eq!(cache.get(k3.clone()).await.unwrap().unwrap().bytes, p3);

        // Lookup by (app_id, version, None) returns the fresh entry with ETag for If-None-Match.
        let by_app = cache
            .get_by_app_version("com.fabushi.three".into(), "1.0.0".into(), None)
            .await
            .unwrap()
            .expect("by app_id/version hit");
        assert_eq!(by_app.meta.etag.as_deref(), Some("\"etag-3\""));
        assert!(cache.touch(k3.clone()).await.unwrap());

        // Verify zero leftover temp files from atomic writes.
        let blobs_dir = cache.root_dir().join("blobs");
        let leftovers: Vec<_> = fs::read_dir(&blobs_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        // Tamper with k1's blob on disk -> get() MUST fail closed and self-heal.
        let k1_blob = blobs_dir.join(format!("{}.bin", k1.storage_hash()));
        fs::write(&k1_blob, vec![b'X'; 1024]).unwrap();
        assert!(cache.get(k1.clone()).await.unwrap().is_none());
        assert!(!k1_blob.exists(), "corrupted blob must be evicted");
        assert_eq!(cache.entry_count().await.unwrap(), 1);
    }
}
