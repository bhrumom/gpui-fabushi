//! Persistent atomic disk + RAM LRU first-frame JPEG poster cache (`~/.fabushi/cache/scene_posters`).
//!
//! Zero synchronous disk I/O on construction (`open_default_lazy`) or hot RAM hits (`get_ram`);
//! 64 MiB bounded RAM LRU + 256 MiB bounded disk LRU with SHA-256 hex path-safe filenames.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::{Mutex, RwLock};

use crate::apps::package::sha256_hex;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

/// Default bounded RAM LRU ceiling for JPEG poster bytes (`64 MiB`).
pub const DEFAULT_POSTER_RAM_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default bounded persistent disk ceiling under `~/.fabushi/cache/scene_posters` (`256 MiB`).
pub const DEFAULT_POSTER_DISK_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Hard single-poster payload limit (`4 MiB`).
pub const MAX_POSTER_ENTRY_BYTES: usize = 4 * 1024 * 1024;

struct RamPosterEntry { bytes: Arc<Vec<u8>>, size_bytes: usize, tick: u64 }

struct RamPosterLru {
    entries: HashMap<String, RamPosterEntry>,
    total_bytes: usize,
    tick: u64,
    max_bytes: usize,
}

impl RamPosterLru {
    fn new(max_bytes: usize) -> Self {
        Self { entries: HashMap::new(), total_bytes: 0, tick: 0, max_bytes: max_bytes.max(64 * 1024) }
    }
    fn get(&mut self, safe_key: &str) -> Option<Arc<Vec<u8>>> {
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        let entry = self.entries.get_mut(safe_key)?;
        entry.tick = next;
        Some(Arc::clone(&entry.bytes))
    }
    fn insert(&mut self, safe_key: String, bytes: Arc<Vec<u8>>) {
        let sz = bytes.len();
        if sz == 0 || sz > self.max_bytes { return; }
        if let Some(prev) = self.entries.remove(&safe_key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size_bytes);
        }
        while !self.entries.is_empty() && self.total_bytes.saturating_add(sz) > self.max_bytes {
            let Some(victim) = self.entries.iter().min_by_key(|(_, e)| e.tick).map(|(k, _)| k.clone()) else { break; };
            if let Some(ev) = self.entries.remove(&victim) { self.total_bytes = self.total_bytes.saturating_sub(ev.size_bytes); }
        }
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        self.total_bytes = self.total_bytes.saturating_add(sz);
        self.entries.insert(safe_key, RamPosterEntry { bytes, size_bytes: sz, tick: next });
    }
}

#[derive(Debug, Clone, Copy)]
struct DiskPosterTrack { size_bytes: u64, last_touch: u64 }

struct ScenePosterCacheInner {
    root_dir: PathBuf,
    max_disk_bytes: u64,
    ram: RwLock<RamPosterLru>,
    disk_write_lock: Mutex<()>,
    disk_entries: Mutex<Option<HashMap<String, DiskPosterTrack>>>,
    touch_clock: AtomicU64,
}

impl ScenePosterCacheInner {
    fn poster_path(&self, safe_key: &str) -> PathBuf { self.root_dir.join(format!("{safe_key}.jpg")) }
    fn next_touch(&self) -> u64 { self.touch_clock.fetch_add(1, Ordering::Relaxed) }

    fn persist_poster_sync(&self, safe_key: &str, bytes: &[u8]) {
        let size_bytes = bytes.len() as u64;
        if size_bytes == 0 || size_bytes > self.max_disk_bytes { return; }
        let _guard = self.disk_write_lock.lock();
        if write_file_atomic(&self.poster_path(safe_key), bytes, false).is_err() { return; }
        let mut entries_opt = self.disk_entries.lock();
        let map = entries_opt.get_or_insert_with(|| self.scan_existing_posters());
        map.insert(safe_key.to_string(), DiskPosterTrack { size_bytes, last_touch: self.next_touch() });
        let mut total_bytes: u64 = map.values().map(|e| e.size_bytes).sum();
        while total_bytes > self.max_disk_bytes {
            let Some(victim) = map.iter().filter(|(k, _)| k.as_str() != safe_key)
                .min_by(|(ka, ea), (kb, eb)| ea.last_touch.cmp(&eb.last_touch).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone()) else { break; };
            if let Some(removed) = map.remove(&victim) {
                total_bytes = total_bytes.saturating_sub(removed.size_bytes);
                let _ = fs::remove_file(self.poster_path(&victim));
            }
        }
    }

    fn scan_existing_posters(&self) -> HashMap<String, DiskPosterTrack> {
        let mut entries = HashMap::new();
        let Ok(read_dir) = fs::read_dir(&self.root_dir) else { return entries; };
        let mut found: Vec<(String, u64, SystemTime)> = read_dir.flatten().filter_map(|item| {
            let p = item.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jpg") { return None; }
            let stem = p.file_stem()?.to_str()?.to_string();
            let meta = item.metadata().ok()?;
            meta.is_file().then(|| (stem, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)))
        }).collect();
        found.sort_by_key(|(_, _, m)| *m);
        for (stem, size_bytes, _) in found {
            entries.insert(stem, DiskPosterTrack { size_bytes, last_touch: self.next_touch() });
        }
        entries
    }
}

/// Thread-safe lazy persistent JPEG poster cache backed by a 64 MiB RAM LRU and 256 MiB disk LRU.
#[derive(Clone)]
pub struct ScenePosterCache {
    inner: Arc<ScenePosterCacheInner>,
}

impl std::fmt::Debug for ScenePosterCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScenePosterCache")
            .field("root_dir", &self.inner.root_dir)
            .field("max_disk_bytes", &self.inner.max_disk_bytes)
            .finish()
    }
}

impl ScenePosterCache {
    /// Lazily resolves the shared process-wide `~/.fabushi/cache/scene_posters` instance with
    /// **ZERO** synchronous disk I/O on construction.
    pub fn open_default_lazy() -> Arc<Self> {
        static DEFAULT_CACHE: std::sync::OnceLock<Arc<ScenePosterCache>> =
            std::sync::OnceLock::new();
        Arc::clone(DEFAULT_CACHE.get_or_init(|| {
            let root_dir = BrandConfigPaths::detect()
                .map(|paths| paths.primary_file_for_write("cache/scene_posters"))
                .unwrap_or_else(|| std::env::temp_dir().join("fabushi-scene-posters"));
            Self::new_at(
                root_dir,
                DEFAULT_POSTER_RAM_MAX_BYTES,
                DEFAULT_POSTER_DISK_MAX_BYTES,
            )
        }))
    }

    /// Canonical `ScenePosterCache` key for a `.fapp` bundle (`fapp:<app_id_lower>@<version>`).
    pub fn fapp_poster_key(app_id: &str, version: &str) -> String {
        format!(
            "fapp:{}@{}",
            app_id.trim().to_ascii_lowercase(),
            version.trim()
        )
    }

    /// Canonical `ScenePosterCache` key for a playable `.fapp` game (`game:<app_id_lower>`).
    pub fn game_poster_key(app_id: &str) -> String {
        format!("game:{}", app_id.trim().to_ascii_lowercase())
    }

    /// Creates a lazy poster cache rooted at `root_dir` with explicit RAM and disk byte budgets.
    pub fn new_at(root_dir: impl Into<PathBuf>, max_ram_bytes: usize, max_disk_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(ScenePosterCacheInner {
                root_dir: root_dir.into(),
                max_disk_bytes: max_disk_bytes.max(64 * 1024),
                ram: RwLock::new(RamPosterLru::new(max_ram_bytes)),
                disk_write_lock: Mutex::new(()),
                disk_entries: Mutex::new(None),
                touch_clock: AtomicU64::new(1),
            }),
        })
    }

    pub fn root_dir(&self) -> &Path { &self.inner.root_dir }

    /// Deterministically hashes an arbitrary slide/app key into a path-traversal-proof 64-hex stem.
    pub fn sanitize_poster_key(raw: &str) -> String { sha256_hex(raw.trim().as_bytes()) }

    /// Instant RAM-only lookup (zero disk I/O; safe on the UI thread).
    pub fn get_ram(&self, key: &str) -> Option<Arc<Vec<u8>>> {
        if key.trim().is_empty() { return None; }
        let safe_key = Self::sanitize_poster_key(key);
        self.inner.ram.read().entries.get(&safe_key).map(|e| Arc::clone(&e.bytes))
    }

    /// Instant RAM membership check (zero disk I/O; safe on the UI thread).
    pub fn has_ram(&self, key: &str) -> bool {
        !key.trim().is_empty() && self.inner.ram.read().entries.contains_key(&Self::sanitize_poster_key(key))
    }

    /// Pre-seeds the `64 MiB` RAM LRU with embedded `.fapp` cover asset bytes
    /// (`manifest.interactive.coverAsset`) ONLY when no captured poster exists yet in RAM or on disk.
    ///
    /// If a captured first-frame `.jpg` already exists on disk, warms that captured poster into RAM
    /// instead of overwriting it with static cover bytes. Never writes static cover bytes to disk.
    pub fn seed_ram_if_absent(&self, key: &str, cover_bytes: Vec<u8>) -> bool {
        if key.trim().is_empty() || cover_bytes.is_empty() || cover_bytes.len() > MAX_POSTER_ENTRY_BYTES {
            return false;
        }
        let shared = Arc::new(cover_bytes);
        self.seed_ram_shared_if_absent(key, &shared)
    }

    /// Shared-buffer variant of [`Self::seed_ram_if_absent`] avoiding extra byte copies.
    pub fn seed_ram_shared_if_absent(&self, key: &str, cover_bytes: &Arc<Vec<u8>>) -> bool {
        if key.trim().is_empty() || cover_bytes.is_empty() || cover_bytes.len() > MAX_POSTER_ENTRY_BYTES {
            return false;
        }
        if self.has_ram(key) {
            return false;
        }
        if self.load_or_read_disk(key).is_some() {
            return false;
        }
        let safe_key = Self::sanitize_poster_key(key);
        let mut guard = self.inner.ram.write();
        if guard.entries.contains_key(&safe_key) {
            return false;
        }
        guard.insert(safe_key, Arc::clone(cover_bytes));
        true
    }

    /// Checks RAM first; on miss reads `<root>/<sha256>.jpg` from disk and warms the RAM LRU.
    pub fn load_or_read_disk(&self, key: &str) -> Option<Arc<Vec<u8>>> {
        if key.trim().is_empty() { return None; }
        let safe_key = Self::sanitize_poster_key(key);
        if let Some(hit) = self.inner.ram.write().get(&safe_key) { return Some(hit); }
        let path = self.inner.poster_path(&safe_key);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_POSTER_ENTRY_BYTES as u64 {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        if bytes.is_empty() || bytes.len() > MAX_POSTER_ENTRY_BYTES { return None; }
        if let Some(ref mut map) = *self.inner.disk_entries.lock() && let Some(t) = map.get_mut(&safe_key) {
            t.last_touch = self.inner.next_touch();
        }
        let shared = Arc::new(bytes);
        self.inner.ram.write().insert(safe_key, Arc::clone(&shared));
        Some(shared)
    }

    /// Inserts `jpeg` into the RAM LRU immediately and persists atomically to disk with bounded LRU.
    pub fn put_poster_jpeg(&self, key: &str, jpeg: Vec<u8>) {
        if key.trim().is_empty() || jpeg.is_empty() || jpeg.len() > MAX_POSTER_ENTRY_BYTES { return; }
        let safe_key = Self::sanitize_poster_key(key);
        let shared = Arc::new(jpeg);
        self.inner.ram.write().insert(safe_key.clone(), Arc::clone(&shared));
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = Arc::clone(&self.inner);
            handle.spawn_blocking(move || inner.persist_poster_sync(&safe_key, &shared));
        } else {
            self.inner.persist_poster_sync(&safe_key, &shared);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn poster_cache_is_lazy_sanitizes_keys_roundtrips_and_evicts_disk_lru() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("scene_posters");
        let cache = ScenePosterCache::new_at(&root, 128 * 1024, 96 * 1024);
        assert!(!root.exists(), "construction must perform zero disk I/O");
        let safe = ScenePosterCache::sanitize_poster_key("../evil/world-slices-xxl@1.0.0");
        assert!(safe.len() == 64 && safe.bytes().all(|b| b.is_ascii_hexdigit()));

        let (jpg_a, jpg_b, jpg_c) = (vec![0xFFu8; 40 * 1024], vec![0xEEu8; 40 * 1024], vec![0xDDu8; 40 * 1024]);
        cache.put_poster_jpeg("scene:a", jpg_a.clone());
        assert!(cache.has_ram("scene:a") && cache.get_ram("scene:a").unwrap().as_slice() == jpg_a.as_slice());
        cache.put_poster_jpeg("scene:b", jpg_b.clone());
        cache.put_poster_jpeg("scene:c", jpg_c.clone());

        let reopened = ScenePosterCache::new_at(&root, 128 * 1024, 96 * 1024);
        assert!(!reopened.has_ram("scene:b") && reopened.load_or_read_disk("scene:a").is_none());
        assert_eq!(reopened.load_or_read_disk("scene:b").unwrap().as_slice(), jpg_b.as_slice());
        assert!(reopened.has_ram("scene:b"));
        assert_eq!(reopened.load_or_read_disk("scene:c").unwrap().as_slice(), jpg_c.as_slice());
    }

    #[test]
    fn seed_ram_if_absent_preseeds_cover_without_clobbering_captured_posters() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("posters_seed");
        let cache = ScenePosterCache::new_at(&root, 256 * 1024, 256 * 1024);
        let key = ScenePosterCache::fapp_poster_key("Com.Fabushi.World-Slices-XXL", "1.0.0");
        assert_eq!(key, "fapp:com.fabushi.world-slices-xxl@1.0.0");

        let cover = b"\x89PNG\r\n\x1a\nCOVER".to_vec();
        assert!(cache.seed_ram_if_absent(&key, cover.clone()));
        assert!(!root.exists(), "RAM cover pre-seed must not write static cover to disk");
        assert_eq!(cache.get_ram(&key).unwrap().as_slice(), cover.as_slice());
        assert!(!cache.seed_ram_if_absent(&key, b"OTHER".to_vec()));

        let captured = b"\xFF\xD8\xFF\xE0CAPTURED_FRAME1".to_vec();
        cache.put_poster_jpeg(&key, captured.clone());
        assert_eq!(cache.get_ram(&key).unwrap().as_slice(), captured.as_slice());

        let cold = ScenePosterCache::new_at(&root, 256 * 1024, 256 * 1024);
        assert!(!cold.seed_ram_if_absent(&key, cover));
        assert_eq!(
            cold.get_ram(&key).unwrap().as_slice(),
            captured.as_slice(),
            "existing disk-persisted captured poster must win over static cover seed"
        );
    }
}
