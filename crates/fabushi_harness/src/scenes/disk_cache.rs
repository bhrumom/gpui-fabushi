//! Bounded persistent local disk cache for Swipe Feed `.fapp` archives and streamed scene assets.
//!
//! Stores verified payloads under `~/.fabushi/cache/scenes/` (via [`crate::brand::BrandConfigPaths`]):
//! - Bounded `256 MiB` LRU eviction on write + atomic writes via [`crate::atomic_io::write_file_atomic`]
//! - Zero-fsync reads: in-memory `RwLock` index updated in RAM on hit (NEVER rewrites `index.json`
//!   on reads), lock released across file reads, hardware-accelerated `ring::digest::SHA256` verify
//! - Non-blocking write-back staging (`put_writeback`) so hydration returns in 0 ms while atomic
//!   disk persistence completes in the background

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::apps::package::sha256_hex;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

use super::runtime_html::{is_patchable_session_token, patch_token_offsets_in_place};

/// Default hard total size cap for the persistent scene disk cache (`256 MiB`).
pub const DEFAULT_SCENE_DISK_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Default maximum number of cached scene/package entries tracked on disk.
pub const DEFAULT_SCENE_DISK_CACHE_MAX_ENTRIES: usize = 512;
/// Default hard total size cap for the persistent L2 prepared-HTML & rewritten-JS disk cache (`128 MiB`).
pub const DEFAULT_PREPARED_DISK_CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Default maximum number of prepared-HTML / rewritten-JS artifacts tracked on disk.
pub const DEFAULT_PREPARED_DISK_CACHE_MAX_ENTRIES: usize = 128;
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
    pub fn new(app_id: impl AsRef<str>, version: impl AsRef<str>, validator: impl AsRef<str>) -> Self {
        Self {
            app_id: app_id.as_ref().trim().to_ascii_lowercase(),
            version: version.as_ref().trim().to_string(),
            validator: validator.as_ref().trim().to_string(),
        }
    }

    /// Computes a collision-resistant, path-traversal-proof 64-hex filename stem for this key.
    pub fn storage_hash(&self) -> String {
        let mut raw = String::with_capacity(self.app_id.len() + self.version.len() + self.validator.len() + 2);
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_policy_tag: Option<String>,
    pub size_bytes: u64,
    pub last_accessed_ms: u64,
}

/// Verified cached entry returned by [`SceneDiskCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneDiskCacheEntry {
    pub meta: SceneDiskCacheMeta,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SceneDiskCacheIndex {
    schema_version: u32,
    entries: HashMap<String, SceneDiskCacheMeta>,
}

struct PendingWriteEntry {
    meta: SceneDiskCacheMeta,
    bytes: Arc<Vec<u8>>,
}

struct SceneDiskCacheInner {
    root_dir: PathBuf,
    max_bytes: u64,
    max_entries: usize,
    write_lock: Mutex<()>,
    index_mem: RwLock<Option<SceneDiskCacheIndex>>,
    pending_writes: RwLock<HashMap<String, PendingWriteEntry>>,
    access_clock: AtomicU64,
}

/// Thread-safe, bounded persistent disk cache for `.fapp` archives and scene stream assets.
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
    pub fn default_cache_dir() -> Option<PathBuf> {
        BrandConfigPaths::detect().map(|paths| paths.primary_file_for_write("cache/scenes"))
    }

    pub fn default_prepared_cache_dir() -> Option<PathBuf> {
        BrandConfigPaths::detect().map(|paths| paths.primary_file_for_write("cache/scenes_prepared"))
    }

    pub fn open_default() -> Option<Self> {
        Self::default_cache_dir().map(|dir| {
            Self::new(dir, DEFAULT_SCENE_DISK_CACHE_MAX_BYTES, DEFAULT_SCENE_DISK_CACHE_MAX_ENTRIES)
        })
    }

    pub fn new(root_dir: impl Into<PathBuf>, max_bytes: u64, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(SceneDiskCacheInner {
                root_dir: root_dir.into(),
                max_bytes: max_bytes.max(1024),
                max_entries: max_entries.max(1),
                write_lock: Mutex::new(()),
                index_mem: RwLock::new(None),
                pending_writes: RwLock::new(HashMap::new()),
                access_clock: AtomicU64::new(0),
            }),
        }
    }

    pub fn root_dir(&self) -> &Path { &self.inner.root_dir }
    pub fn max_bytes(&self) -> u64 { self.inner.max_bytes }

    pub async fn get(&self, key: SceneDiskCacheKey) -> Result<Option<SceneDiskCacheEntry>, String> {
        if let Some(hit) = self.check_pending_exact(&key) { return Ok(Some(hit)); }
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache get join error: {e}"))?
    }

    pub async fn get_by_app_version(
        &self, app_id: String, version: String, rel_path: Option<String>,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        if let Some(hit) = self.check_pending_by_app_version(&app_id, &version, rel_path.as_deref()) {
            return Ok(Some(hit));
        }
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_by_app_version_sync(&app_id, &version, rel_path.as_deref()))
            .await
            .map_err(|e| format!("scene disk cache lookup join error: {e}"))?
    }

    pub async fn put(
        &self, key: SceneDiskCacheKey, bytes: Vec<u8>, etag: Option<String>,
        content_type: Option<String>, rel_path: Option<String>,
    ) -> Result<SceneDiskCacheMeta, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.put_sync(&key, &bytes, etag, content_type, rel_path))
            .await
            .map_err(|e| format!("scene disk cache put join error: {e}"))?
    }

    /// Stages `bytes` in RAM write-back immediately (0 ms, readable via `get`/`get_by_app_version`)
    /// and spawns atomic disk persistence in the background without blocking on `fsync`.
    pub fn put_writeback(
        &self, key: SceneDiskCacheKey, bytes: Vec<u8>, etag: Option<String>,
        content_type: Option<String>, rel_path: Option<String>,
    ) {
        self.put_writeback_verified(key, bytes, etag, content_type, rel_path, None);
    }

    /// Like [`Self::put_writeback`], additionally persisting a deterministic `verified_policy_tag`
    /// so subsequent restarts can fast-unpack SHA-256-matched archives without redundant SAST scans.
    pub fn put_writeback_verified(
        &self, key: SceneDiskCacheKey, bytes: Vec<u8>, etag: Option<String>,
        content_type: Option<String>, rel_path: Option<String>,
        verified_policy_tag: Option<String>,
    ) {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty()
            || bytes.is_empty() || bytes.len() > MAX_SCENE_DISK_CACHE_ENTRY_BYTES
            || bytes.len() as u64 > self.inner.max_bytes
        {
            return;
        }
        let storage_hash = key.storage_hash();
        let access_ms = self.next_access_ms();
        let clean_tag = verified_policy_tag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let meta = SceneDiskCacheMeta {
            app_id: key.app_id.clone(), version: key.version.clone(), validator: key.validator.clone(),
            sha256: ring_sha256_hex(&bytes),
            etag: etag.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            content_type: content_type.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            rel_path: rel_path.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            verified_policy_tag: clean_tag.clone(),
            size_bytes: bytes.len() as u64, last_accessed_ms: access_ms,
        };
        let shared = Arc::new(bytes);
        self.inner.pending_writes.write().insert(
            storage_hash.clone(),
            PendingWriteEntry { meta, bytes: Arc::clone(&shared) },
        );
        let this = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _ = this.put_sync_inner(&key, &shared, etag, content_type, rel_path, clean_tag);
                this.clear_pending_if_matching(&storage_hash, access_ms);
            });
        } else {
            let _ = this.put_sync_inner(&key, &shared, etag, content_type, rel_path, clean_tag);
            this.clear_pending_if_matching(&storage_hash, access_ms);
        }
    }

    pub async fn touch(&self, key: SceneDiskCacheKey) -> Result<bool, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.touch_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache touch join error: {e}"))?
    }

    pub async fn remove(&self, key: SceneDiskCacheKey) -> Result<bool, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.remove_sync(&key))
            .await
            .map_err(|e| format!("scene disk cache remove join error: {e}"))?
    }

    pub async fn total_bytes(&self) -> Result<u64, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.ensure_index_loaded();
            Ok::<u64, String>(this.inner.index_mem.read().as_ref().map_or(0, Self::index_total_bytes))
        })
        .await
        .map_err(|e| format!("scene disk cache stats join error: {e}"))?
    }

    pub async fn entry_count(&self) -> Result<usize, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.ensure_index_loaded();
            Ok::<usize, String>(this.inner.index_mem.read().as_ref().map_or(0, |idx| idx.entries.len()))
        })
        .await
        .map_err(|e| format!("scene disk cache count join error: {e}"))?
    }

    fn index_path(&self) -> PathBuf { self.inner.root_dir.join("index.json") }
    fn blob_path(&self, storage_hash: &str) -> PathBuf { self.inner.root_dir.join("blobs").join(format!("{storage_hash}.bin")) }

    fn clear_pending_if_matching(&self, storage_hash: &str, access_ms: u64) {
        let mut pending = self.inner.pending_writes.write();
        if pending.get(storage_hash).is_some_and(|e| e.meta.last_accessed_ms <= access_ms) {
            pending.remove(storage_hash);
        }
    }

    fn check_pending_exact(&self, key: &SceneDiskCacheKey) -> Option<SceneDiskCacheEntry> {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty() { return None; }
        let hit = self.inner.pending_writes.read().get(&key.storage_hash())?.clone_entry();
        Some(hit)
    }

    fn check_pending_by_app_version(&self, app_id: &str, version: &str, rel_path: Option<&str>) -> Option<SceneDiskCacheEntry> {
        let (clean_app, clean_ver) = (app_id.trim().to_ascii_lowercase(), version.trim());
        let clean_rel = rel_path.map(str::trim).filter(|s| !s.is_empty());
        if clean_app.is_empty() || clean_ver.is_empty() { return None; }
        self.inner.pending_writes.read().values()
            .filter(|e| e.meta.app_id.eq_ignore_ascii_case(&clean_app) && e.meta.version == clean_ver && e.meta.rel_path.as_deref() == clean_rel)
            .max_by_key(|e| e.meta.last_accessed_ms)
            .map(PendingWriteEntry::clone_entry)
    }

    fn next_access_ms(&self) -> u64 {
        let wall_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut prev = self.inner.access_clock.load(Ordering::Relaxed);
        loop {
            let next = prev.max(wall_ms).saturating_add(1);
            match self.inner.access_clock.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    fn index_total_bytes(index: &SceneDiskCacheIndex) -> u64 {
        index.entries.values().fold(0u64, |acc, m| acc.saturating_add(m.size_bytes))
    }

    fn load_index_from_disk(&self) -> SceneDiskCacheIndex {
        let empty = || SceneDiskCacheIndex { schema_version: INDEX_SCHEMA_VERSION, entries: HashMap::new() };
        let path = self.index_path();
        let Ok(meta) = fs::symlink_metadata(&path) else { return empty(); };
        if !meta.file_type().is_file() || meta.len() > MAX_INDEX_FILE_BYTES { return empty(); }
        match fs::read(&path).ok().and_then(|raw| serde_json::from_slice::<SceneDiskCacheIndex>(&raw).ok()) {
            Some(mut parsed) if parsed.schema_version == INDEX_SCHEMA_VERSION => {
                if let Some(max_ts) = parsed.entries.values().map(|e| e.last_accessed_ms).max() {
                    let _ = self.inner.access_clock.fetch_max(max_ts, Ordering::AcqRel);
                }
                parsed.entries.retain(|k, _| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()));
                parsed
            }
            _ => empty(),
        }
    }

    fn ensure_index_loaded(&self) {
        if self.inner.index_mem.read().is_some() { return; }
        let loaded = self.load_index_from_disk();
        let mut guard = self.inner.index_mem.write();
        if guard.is_none() { *guard = Some(loaded); }
    }

    fn save_index_locked(&self, index: &SceneDiskCacheIndex) -> Result<(), String> {
        let payload = serde_json::to_vec(index).map_err(|e| format!("failed serializing scene disk cache index: {e}"))?;
        write_file_atomic(&self.index_path(), &payload, false)
            .map_err(|e| format!("failed atomically saving scene disk cache index: {e}"))
    }

    fn evict_corrupt_entry(&self, storage_hash: &str, path: &Path) {
        let _ = fs::remove_file(path);
        let _write_guard = self.inner.write_lock.lock();
        let snapshot = self.inner.index_mem.write().as_mut().and_then(|idx| {
            idx.entries.remove(storage_hash)?;
            Some(idx.clone())
        });
        if let Some(idx) = snapshot { let _ = self.save_index_locked(&idx); }
    }

    /// Reads & SHA-256 verifies a blob OUTSIDE locks and updates LRU purely in memory (0 fsync!).
    fn read_verified_blob_zero_fsync(
        &self, storage_hash: &str, existing_meta: SceneDiskCacheMeta,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        let path = self.blob_path(storage_hash);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() && m.len() <= MAX_SCENE_DISK_CACHE_ENTRY_BYTES as u64 => m,
            _ => { self.evict_corrupt_entry(storage_hash, &path); return Ok(None); }
        };
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => { self.evict_corrupt_entry(storage_hash, &path); return Ok(None); }
            Err(err) => return Err(format!("failed reading scene cache blob: {err}")),
        };
        if bytes.len() as u64 != meta.len() || !verify_ring_sha256_ct(&bytes, &existing_meta.sha256) {
            self.evict_corrupt_entry(storage_hash, &path);
            return Ok(None);
        }
        let access_ms = self.next_access_ms();
        let mut updated_meta = existing_meta;
        updated_meta.last_accessed_ms = access_ms;
        if let Some(ref mut idx) = *self.inner.index_mem.write()
            && let Some(entry) = idx.entries.get_mut(storage_hash)
        {
            entry.last_accessed_ms = access_ms;
        }
        Ok(Some(SceneDiskCacheEntry { meta: updated_meta, bytes }))
    }

    fn get_sync(&self, key: &SceneDiskCacheKey) -> Result<Option<SceneDiskCacheEntry>, String> {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty() { return Ok(None); }
        if let Some(hit) = self.check_pending_exact(key) { return Ok(Some(hit)); }
        let storage_hash = key.storage_hash();
        self.ensure_index_loaded();
        let Some(meta) = self.inner.index_mem.read().as_ref().and_then(|idx| idx.entries.get(&storage_hash).cloned()) else {
            return Ok(None);
        };
        self.read_verified_blob_zero_fsync(&storage_hash, meta)
    }

    fn get_by_app_version_sync(
        &self, app_id: &str, version: &str, rel_path: Option<&str>,
    ) -> Result<Option<SceneDiskCacheEntry>, String> {
        let (clean_app, clean_ver) = (app_id.trim().to_ascii_lowercase(), version.trim());
        let clean_rel = rel_path.map(str::trim).filter(|s| !s.is_empty());
        if clean_app.is_empty() || clean_ver.is_empty() { return Ok(None); }
        if let Some(hit) = self.check_pending_by_app_version(&clean_app, clean_ver, clean_rel) { return Ok(Some(hit)); }
        self.ensure_index_loaded();
        let best = self.inner.index_mem.read().as_ref().and_then(|idx| {
            idx.entries.iter()
                .filter(|(_, m)| m.app_id.eq_ignore_ascii_case(&clean_app) && m.version == clean_ver && m.rel_path.as_deref() == clean_rel)
                .max_by_key(|(_, m)| m.last_accessed_ms)
                .map(|(k, m)| (k.clone(), m.clone()))
        });
        let Some((hash, meta)) = best else { return Ok(None); };
        self.read_verified_blob_zero_fsync(&hash, meta)
    }

    fn put_sync(
        &self, key: &SceneDiskCacheKey, bytes: &[u8], etag: Option<String>,
        content_type: Option<String>, rel_path: Option<String>,
    ) -> Result<SceneDiskCacheMeta, String> {
        self.put_sync_inner(key, bytes, etag, content_type, rel_path, None)
    }

    fn put_sync_inner(
        &self, key: &SceneDiskCacheKey, bytes: &[u8], etag: Option<String>,
        content_type: Option<String>, rel_path: Option<String>,
        verified_policy_tag: Option<String>,
    ) -> Result<SceneDiskCacheMeta, String> {
        if key.app_id.trim().is_empty() || key.version.trim().is_empty() {
            return Err("scene disk cache key requires non-empty app_id and version".to_string());
        }
        if bytes.is_empty() || bytes.len() > MAX_SCENE_DISK_CACHE_ENTRY_BYTES {
            return Err(format!("scene disk cache payload size {} is empty or exceeds {} bytes", bytes.len(), MAX_SCENE_DISK_CACHE_ENTRY_BYTES));
        }
        let size_bytes = bytes.len() as u64;
        if size_bytes > self.inner.max_bytes {
            return Err(format!("scene disk cache payload ({size_bytes} bytes) exceeds cache budget ({} bytes)", self.inner.max_bytes));
        }
        let storage_hash = key.storage_hash();
        let sha256 = ring_sha256_hex(bytes);
        let _write_guard = self.inner.write_lock.lock();
        write_file_atomic(&self.blob_path(&storage_hash), bytes, false)
            .map_err(|e| format!("failed atomically writing scene cache blob: {e}"))?;

        self.ensure_index_loaded();
        let meta = SceneDiskCacheMeta {
            app_id: key.app_id.clone(), version: key.version.clone(), validator: key.validator.clone(),
            sha256,
            etag: etag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            content_type: content_type.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            rel_path: rel_path.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            verified_policy_tag: verified_policy_tag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            size_bytes, last_accessed_ms: self.next_access_ms(),
        };
        let (snapshot, evicted) = {
            let mut guard = self.inner.index_mem.write();
            let index = guard.get_or_insert_with(|| SceneDiskCacheIndex { schema_version: INDEX_SCHEMA_VERSION, entries: HashMap::new() });
            index.entries.insert(storage_hash.clone(), meta.clone());
            let mut victims = Vec::new();
            while index.entries.len() > self.inner.max_entries || Self::index_total_bytes(index) > self.inner.max_bytes {
                let Some(victim) = index.entries.iter()
                    .filter(|(k, _)| k.as_str() != storage_hash.as_str())
                    .min_by(|(ka, ma), (kb, mb)| ma.last_accessed_ms.cmp(&mb.last_accessed_ms).then_with(|| ka.cmp(kb)))
                    .map(|(k, _)| k.clone()) else { break; };
                index.entries.remove(&victim);
                victims.push(victim);
            }
            (index.clone(), victims)
        };
        for victim in evicted { let _ = fs::remove_file(self.blob_path(&victim)); }
        self.save_index_locked(&snapshot)?;
        Ok(meta)
    }

    fn touch_sync(&self, key: &SceneDiskCacheKey) -> Result<bool, String> {
        let storage_hash = key.storage_hash();
        if self.inner.pending_writes.read().contains_key(&storage_hash) { return Ok(true); }
        self.ensure_index_loaded();
        if !self.inner.index_mem.read().as_ref().is_some_and(|idx| idx.entries.contains_key(&storage_hash)) {
            return Ok(false);
        }
        let path = self.blob_path(&storage_hash);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            self.evict_corrupt_entry(&storage_hash, &path);
            return Ok(false);
        }
        if let Some(ref mut idx) = *self.inner.index_mem.write()
            && let Some(entry) = idx.entries.get_mut(&storage_hash)
        {
            entry.last_accessed_ms = self.next_access_ms();
        }
        Ok(true)
    }

    fn remove_sync(&self, key: &SceneDiskCacheKey) -> Result<bool, String> {
        let storage_hash = key.storage_hash();
        self.inner.pending_writes.write().remove(&storage_hash);
        let _write_guard = self.inner.write_lock.lock();
        self.ensure_index_loaded();
        let _ = fs::remove_file(self.blob_path(&storage_hash));
        let snapshot = self.inner.index_mem.write().as_mut().and_then(|idx| {
            idx.entries.remove(&storage_hash)?;
            Some(idx.clone())
        });
        if let Some(idx) = snapshot { self.save_index_locked(&idx)?; return Ok(true); }
        Ok(false)
    }
}

impl PendingWriteEntry {
    fn clone_entry(&self) -> SceneDiskCacheEntry {
        SceneDiskCacheEntry { meta: self.meta.clone(), bytes: (*self.bytes).clone() }
    }
}

const FPREP_MAGIC: &[u8; 8] = b"FPREP01\0";
const MAX_PREPARED_DISK_HEADER_BYTES: usize = 64 * 1024;
const MAX_PREPARED_DISK_ENTRY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct PreparedDiskHeader {
    epoch: String, kind: String, source_sha256: String, etag: String, csp: String,
    token_offsets: Vec<u32>, body_len: u32, body_sha256: String,
}

#[derive(Debug, Clone, Copy)]
struct DiskEntryTrack { size_bytes: u64, last_touch: u64 }

fn ring_sha256_hex(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn verify_ring_sha256_ct(bytes: &[u8], expected_hex: &str) -> bool {
    let actual = ring_sha256_hex(bytes);
    let (a, b) = (actual.as_bytes(), expected_hex.as_bytes());
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Direct-addressed, bounded, atomic-write L2 disk cache under `~/.fabushi/cache/scenes_prepared/`.
pub(super) struct PreparedDiskCache {
    root_dir: PathBuf,
    max_bytes: u64,
    max_entries: usize,
    write_lock: Mutex<()>,
    entries_mem: Mutex<Option<HashMap<String, DiskEntryTrack>>>,
    touch_clock: AtomicU64,
}

impl PreparedDiskCache {
    pub(super) fn new(root_dir: PathBuf, max_bytes: u64, max_entries: usize) -> Self {
        Self {
            root_dir,
            max_bytes: max_bytes.max(1024),
            max_entries: max_entries.max(1),
            write_lock: Mutex::new(()),
            entries_mem: Mutex::new(None),
            touch_clock: AtomicU64::new(1),
        }
    }

    fn entry_path(&self, key_hash: &str) -> PathBuf { self.root_dir.join(format!("{key_hash}.fprep")) }
    fn next_touch(&self) -> u64 { self.touch_clock.fetch_add(1, Ordering::Relaxed) }

    pub(super) fn read_entry_sync(
        &self, key_hash: &str, expected_epoch: &str, expected_kind: &str,
        expected_source_sha256: &str, session_token: &str,
    ) -> Option<(Bytes, String, String)> {
        if !is_patchable_session_token(session_token) { return None; }
        let path = self.entry_path(key_hash);
        let meta = fs::symlink_metadata(&path).ok()?;
        let max_file = (MAX_PREPARED_DISK_ENTRY_BYTES + MAX_PREPARED_DISK_HEADER_BYTES + 12) as u64;
        let corrupt = || -> Option<(Bytes, String, String)> { let _ = fs::remove_file(&path); None };
        if !meta.file_type().is_file() || meta.len() < 12 || meta.len() > max_file { return corrupt(); }
        let mut file = File::open(&path).ok()?;
        let mut prefix = [0u8; 12];
        if file.read_exact(&mut prefix).is_err() || &prefix[..8] != FPREP_MAGIC { return corrupt(); }
        let header_len = u32::from_le_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]) as usize;
        if header_len == 0 || header_len > MAX_PREPARED_DISK_HEADER_BYTES { return corrupt(); }
        let mut hdr_buf = vec![0u8; header_len];
        if file.read_exact(&mut hdr_buf).is_err() { return corrupt(); }
        let Ok(hdr) = serde_json::from_slice::<PreparedDiskHeader>(&hdr_buf) else { return corrupt(); };
        if hdr.epoch != expected_epoch || hdr.kind != expected_kind
            || hdr.source_sha256 != expected_source_sha256
            || hdr.body_len as usize > MAX_PREPARED_DISK_ENTRY_BYTES
        {
            return None;
        }
        if meta.len() != 12u64 + header_len as u64 + hdr.body_len as u64 { return corrupt(); }
        let mut body = vec![0u8; hdr.body_len as usize];
        if file.read_exact(&mut body).is_err()
            || !verify_ring_sha256_ct(&body, &hdr.body_sha256)
            || !patch_token_offsets_in_place(&mut body, &hdr.token_offsets, session_token)
        {
            return corrupt();
        }
        if let Some(ref mut map) = *self.entries_mem.lock() && let Some(e) = map.get_mut(key_hash) {
            e.last_touch = self.next_touch();
        }
        Some((Bytes::from(body), hdr.etag, hdr.csp))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_entry_sync(
        &self, key_hash: &str, epoch: &str, kind: &str, source_sha256: &str,
        etag: &str, csp: &str, template_body: &[u8], token_offsets: &[u32],
    ) {
        if template_body.is_empty() || template_body.len() > MAX_PREPARED_DISK_ENTRY_BYTES { return; }
        let Ok(body_len) = u32::try_from(template_body.len()) else { return; };
        let hdr = PreparedDiskHeader {
            epoch: epoch.to_string(), kind: kind.to_string(), source_sha256: source_sha256.to_string(),
            etag: etag.to_string(), csp: csp.to_string(), token_offsets: token_offsets.to_vec(),
            body_len, body_sha256: ring_sha256_hex(template_body),
        };
        let Ok(hdr_bytes) = serde_json::to_vec(&hdr) else { return; };
        if hdr_bytes.len() > MAX_PREPARED_DISK_HEADER_BYTES { return; }
        let total_len = 12 + hdr_bytes.len() + template_body.len();
        if total_len as u64 > self.max_bytes { return; }
        let mut blob = Vec::with_capacity(total_len);
        blob.extend_from_slice(FPREP_MAGIC);
        blob.extend_from_slice(&(hdr_bytes.len() as u32).to_le_bytes());
        blob.extend_from_slice(&hdr_bytes);
        blob.extend_from_slice(template_body);

        let _write_guard = self.write_lock.lock();
        if write_file_atomic(&self.entry_path(key_hash), &blob, false).is_err() { return; }
        let mut mem_opt = self.entries_mem.lock();
        let map = mem_opt.get_or_insert_with(|| self.scan_existing_entries());
        map.insert(key_hash.to_string(), DiskEntryTrack { size_bytes: blob.len() as u64, last_touch: self.next_touch() });
        let mut total_bytes: u64 = map.values().map(|e| e.size_bytes).sum();
        while map.len() > self.max_entries || total_bytes > self.max_bytes {
            let Some(victim) = map.iter().filter(|(k, _)| k.as_str() != key_hash)
                .min_by(|(ka, ea), (kb, eb)| ea.last_touch.cmp(&eb.last_touch).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone()) else { break; };
            if let Some(removed) = map.remove(&victim) {
                total_bytes = total_bytes.saturating_sub(removed.size_bytes);
                let _ = fs::remove_file(self.entry_path(&victim));
            }
        }
    }

    fn scan_existing_entries(&self) -> HashMap<String, DiskEntryTrack> {
        let mut entries = HashMap::new();
        let Ok(read_dir) = fs::read_dir(&self.root_dir) else { return entries; };
        let mut found: Vec<(String, u64, SystemTime)> = read_dir.flatten().filter_map(|item| {
            let p = item.path();
            if p.extension().and_then(|e| e.to_str()) != Some("fprep") { return None; }
            let stem = p.file_stem()?.to_str()?.to_string();
            let meta = item.metadata().ok()?;
            meta.is_file().then(|| (stem, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)))
        }).collect();
        found.sort_by_key(|(_, _, m)| *m);
        for (stem, size_bytes, _) in found {
            entries.insert(stem, DiskEntryTrack { size_bytes, last_touch: self.next_touch() });
        }
        entries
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
        assert!(!dir.to_string_lossy().contains(".openbot") && !dir.to_string_lossy().contains(".hermes"));
        let prepared = paths.primary_file_for_write("cache/scenes_prepared");
        assert!(prepared.ends_with(".fabushi/cache/scenes_prepared"));
    }

    #[tokio::test]
    async fn disk_cache_zero_fsync_reads_enforces_lru_cap_and_heals_corruption() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = SceneDiskCache::new(tmp.path().join("scenes"), 2560, 16);
        let k1 = SceneDiskCacheKey::new("com.fabushi.one", "1.0.0", "etag-1");
        let k2 = SceneDiskCacheKey::new("com.fabushi.two", "1.0.0", "etag-2");
        let k3 = SceneDiskCacheKey::new("com.fabushi.three", "1.0.0", "etag-3");
        let (p1, p2, p3) = (vec![b'A'; 1024], vec![b'B'; 1024], vec![b'C'; 1024]);

        cache.put(k1.clone(), p1.clone(), Some("\"etag-1\"".into()), None, None).await.unwrap();
        cache.put(k2.clone(), p2.clone(), Some("\"etag-2\"".into()), None, None).await.unwrap();
        assert_eq!(cache.total_bytes().await.unwrap(), 2048);

        let idx_path = cache.root_dir().join("index.json");
        let idx_before = fs::read(&idx_path).unwrap();
        let hit1 = cache.get(k1.clone()).await.unwrap().expect("k1 hit");
        assert_eq!(hit1.bytes, p1);
        assert_eq!(fs::read(&idx_path).unwrap(), idx_before, "get() must not rewrite index.json");

        cache.put(k3.clone(), p3.clone(), Some("\"etag-3\"".into()), None, None).await.unwrap();
        assert_eq!(cache.total_bytes().await.unwrap(), 2048);
        assert_eq!(cache.entry_count().await.unwrap(), 2);
        assert!(cache.get(k2.clone()).await.unwrap().is_none());
        assert_eq!(cache.get(k1.clone()).await.unwrap().unwrap().bytes, p1);
        assert_eq!(cache.get(k3.clone()).await.unwrap().unwrap().bytes, p3);

        let by_app = cache.get_by_app_version("com.fabushi.three".into(), "1.0.0".into(), None)
            .await.unwrap().expect("by app_id/version hit");
        assert_eq!(by_app.meta.etag.as_deref(), Some("\"etag-3\""));
        assert!(cache.touch(k3.clone()).await.unwrap());

        let blobs_dir = cache.root_dir().join("blobs");
        let leftovers: Vec<_> = fs::read_dir(&blobs_dir).unwrap().filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-")).collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let k1_blob = blobs_dir.join(format!("{}.bin", k1.storage_hash()));
        fs::write(&k1_blob, vec![b'X'; 1024]).unwrap();
        assert!(cache.get(k1.clone()).await.unwrap().is_none());
        assert!(!k1_blob.exists(), "corrupted blob must be evicted");
        assert_eq!(cache.entry_count().await.unwrap(), 1);
    }
}
