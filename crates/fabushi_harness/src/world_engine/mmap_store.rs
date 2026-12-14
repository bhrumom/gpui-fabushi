//! Persistent zero-copy local world archive (`.fbworld`), AOT performance profile, and
//! compiled GPU shader binary cache under `~/.fabushi/world_cache/`.
//!
//! Honors `FABUSHI_CONFIG_DIR` / `FABUSHI_HOME` / `HOME` via [`BrandConfigPaths`], never
//! deletes legacy directories, uses atomic temp-file + rename persistence via
//! [`write_file_atomic`], and enforces bounded LRU eviction in both RAM and disk.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

use super::distiller::ScenePerfProfile;
use super::format::{AlignedWorldBytes, FbWorldArchive, WorldFormatError};

/// Default relative directory inside `~/.fabushi/`.
pub const WORLD_CACHE_REL_DIR: &str = "world_cache";
/// Default RAM LRU ceiling (256 MiB).
pub const DEFAULT_WORLD_RAM_CAP_BYTES: usize = 256 * 1024 * 1024;
/// Default on-disk LRU ceiling (1 GiB).
pub const DEFAULT_WORLD_DISK_CAP_BYTES: u64 = 1024 * 1024 * 1024;

/// Configuration for [`WorldEngineStore`].
#[derive(Debug, Clone)]
pub struct WorldStoreConfig {
    pub root_dir: PathBuf,
    pub max_ram_bytes: usize,
    pub max_disk_bytes: u64,
}

impl WorldStoreConfig {
    pub fn for_root(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            max_ram_bytes: DEFAULT_WORLD_RAM_CAP_BYTES,
            max_disk_bytes: DEFAULT_WORLD_DISK_CAP_BYTES,
        }
    }
}

/// Live telemetry snapshot for [`WorldEngineStore`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldCacheTelemetry {
    pub ram_hits: u64,
    pub disk_hits: u64,
    pub misses: u64,
    pub stores: u64,
    pub evictions: u64,
    pub shader_hits: u64,
    pub shader_misses: u64,
    pub ram_entries: usize,
    pub ram_bytes: usize,
    pub disk_bytes: u64,
    pub last_open_us: u64,
}

/// Errors produced by [`WorldEngineStore`].
#[derive(Debug, Error)]
pub enum WorldStoreError {
    #[error("world cache I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("world archive format error: {0}")]
    Format(#[from] WorldFormatError),
    #[error("invalid world cache key `{0}`")]
    InvalidKey(String),
    #[error("world profile JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

struct RamWorldEntry {
    archive: FbWorldArchive,
    byte_len: usize,
    last_touch: u64,
}

#[derive(Default)]
struct StoreState {
    ram_worlds: HashMap<String, RamWorldEntry>,
    ram_shaders: HashMap<String, Arc<[u8]>>,
    ram_profiles: HashMap<String, ScenePerfProfile>,
    ram_world_bytes: usize,
    touch_seq: u64,
    telemetry: WorldCacheTelemetry,
}

/// Thread-safe persistent zero-copy local store for `.fbworld` archives, AOT perf profiles,
/// and GPU pipeline binary caches (`MTLBinaryArchive` / `VkPipelineCache`).
pub struct WorldEngineStore {
    config: WorldStoreConfig,
    state: RwLock<StoreState>,
}

impl WorldEngineStore {
    /// Opens the canonical `~/.fabushi/world_cache/` store (honoring `FABUSHI_HOME`).
    pub fn open_default() -> Result<Self, WorldStoreError> {
        let root_dir = match BrandConfigPaths::detect() {
            Some(paths) => paths.primary_file_for_write(WORLD_CACHE_REL_DIR),
            None => std::env::temp_dir().join("fabushi_world_cache"),
        };
        Self::open(WorldStoreConfig::for_root(root_dir))
    }

    /// Opens a store rooted at an explicit directory with default LRU ceilings.
    pub fn open_at(root_dir: impl Into<PathBuf>) -> Result<Self, WorldStoreError> {
        Self::open(WorldStoreConfig::for_root(root_dir))
    }

    /// Opens a store with custom RAM and disk LRU limits.
    pub fn open(config: WorldStoreConfig) -> Result<Self, WorldStoreError> {
        fs::create_dir_all(config.root_dir.join("worlds"))?;
        fs::create_dir_all(config.root_dir.join("shaders"))?;
        fs::create_dir_all(config.root_dir.join("profiles"))?;

        let disk_bytes = compute_dir_bytes(&config.root_dir.join("worlds"));
        let mut initial = StoreState::default();
        initial.telemetry.disk_bytes = disk_bytes;

        Ok(Self {
            config,
            state: RwLock::new(initial),
        })
    }

    #[inline]
    pub fn root_dir(&self) -> &Path {
        &self.config.root_dir
    }

    /// Atomically persists `archive` to disk and populates the 64-byte aligned RAM LRU cache.
    pub fn put_world(&self, key: &str, archive: &FbWorldArchive) -> Result<PathBuf, WorldStoreError> {
        let safe_key = validate_cache_key(key)?;
        let path = self.world_file_path(safe_key);
        write_file_atomic(&path, archive.as_bytes(), false)?;

        let mut state = self.state.write();
        state.telemetry.stores = state.telemetry.stores.saturating_add(1);
        insert_ram_world(&mut state, safe_key, archive.clone(), self.config.max_ram_bytes);
        drop(state);

        let pruned_bytes = self.enforce_disk_lru(safe_key);
        let mut state = self.state.write();
        state.telemetry.disk_bytes = pruned_bytes;
        Ok(path)
    }

    /// Opens a `.fbworld` archive from RAM LRU (or disk into 64-byte aligned RAM on L1 miss).
    pub fn get_world(&self, key: &str) -> Result<Option<FbWorldArchive>, WorldStoreError> {
        let safe_key = validate_cache_key(key)?;
        let started = Instant::now();

        {
            let mut state = self.state.write();
            let seq = state.touch_seq.wrapping_add(1);
            if let Some(entry) = state.ram_worlds.get_mut(safe_key) {
                let cloned = entry.archive.clone();
                entry.last_touch = seq;
                state.touch_seq = seq;
                state.telemetry.ram_hits = state.telemetry.ram_hits.saturating_add(1);
                state.telemetry.last_open_us = started.elapsed().as_micros() as u64;
                return Ok(Some(cloned));
            }
        }

        let path = self.world_file_path(safe_key);
        if !path.is_file() {
            let mut state = self.state.write();
            state.telemetry.misses = state.telemetry.misses.saturating_add(1);
            state.telemetry.last_open_us = started.elapsed().as_micros() as u64;
            return Ok(None);
        }

        let raw = fs::read(&path)?;
        let aligned = AlignedWorldBytes::from_bytes(&raw)?;
        let archive = FbWorldArchive::from_aligned_bytes(aligned)?;

        let mut state = self.state.write();
        state.telemetry.disk_hits = state.telemetry.disk_hits.saturating_add(1);
        insert_ram_world(&mut state, safe_key, archive.clone(), self.config.max_ram_bytes);
        state.telemetry.last_open_us = started.elapsed().as_micros() as u64;
        Ok(Some(archive))
    }

    /// Returns `true` if `key` is resident in RAM or persisted on disk.
    pub fn contains_world(&self, key: &str) -> bool {
        let Ok(safe_key) = validate_cache_key(key) else {
            return false;
        };
        if self.state.read().ram_worlds.contains_key(safe_key) {
            return true;
        }
        self.world_file_path(safe_key).is_file()
    }

    /// Removes `key` from both RAM and disk caches.
    pub fn remove_world(&self, key: &str) -> Result<bool, WorldStoreError> {
        let safe_key = validate_cache_key(key)?;
        let mut removed = false;
        {
            let mut state = self.state.write();
            if let Some(old) = state.ram_worlds.remove(safe_key) {
                state.ram_world_bytes = state.ram_world_bytes.saturating_sub(old.byte_len);
                state.telemetry.ram_entries = state.ram_worlds.len();
                state.telemetry.ram_bytes = state.ram_world_bytes;
                removed = true;
            }
        }
        let path = self.world_file_path(safe_key);
        if path.is_file() {
            fs::remove_file(&path)?;
            removed = true;
            let bytes = compute_dir_bytes(&self.config.root_dir.join("worlds"));
            self.state.write().telemetry.disk_bytes = bytes;
        }
        Ok(removed)
    }

    /// Atomically stores a compiled GPU pipeline binary (`MTLBinaryArchive` / `VkPipelineCache`).
    pub fn put_shader_binary(
        &self,
        shader_key: &str,
        backend: &str,
        binary: &[u8],
    ) -> Result<PathBuf, WorldStoreError> {
        let safe_key = validate_cache_key(shader_key)?;
        let safe_backend = validate_cache_key(backend)?;
        let dir = self.config.root_dir.join("shaders").join(safe_backend);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{safe_key}.bin"));
        write_file_atomic(&path, binary, false)?;

        let cache_id = format!("{safe_backend}/{safe_key}");
        self.state
            .write()
            .ram_shaders
            .insert(cache_id, Arc::from(binary));
        Ok(path)
    }

    /// Loads a persistent compiled GPU shader pipeline binary from RAM or disk.
    pub fn get_shader_binary(
        &self,
        shader_key: &str,
        backend: &str,
    ) -> Result<Option<Arc<[u8]>>, WorldStoreError> {
        let safe_key = validate_cache_key(shader_key)?;
        let safe_backend = validate_cache_key(backend)?;
        let cache_id = format!("{safe_backend}/{safe_key}");

        {
            let mut state = self.state.write();
            if let Some(hit) = state.ram_shaders.get(&cache_id).cloned() {
                state.telemetry.shader_hits = state.telemetry.shader_hits.saturating_add(1);
                return Ok(Some(hit));
            }
        }

        let path = self
            .config
            .root_dir
            .join("shaders")
            .join(safe_backend)
            .join(format!("{safe_key}.bin"));
        if !path.is_file() {
            let mut state = self.state.write();
            state.telemetry.shader_misses = state.telemetry.shader_misses.saturating_add(1);
            return Ok(None);
        }

        let blob: Arc<[u8]> = fs::read(&path)?.into();
        let mut state = self.state.write();
        state.telemetry.shader_hits = state.telemetry.shader_hits.saturating_add(1);
        state.ram_shaders.insert(cache_id, Arc::clone(&blob));
        Ok(Some(blob))
    }

    /// Persists an AOT [`ScenePerfProfile`] JSON alongside its cached `.fbworld` archive.
    pub fn put_perf_profile(
        &self,
        key: &str,
        profile: &ScenePerfProfile,
    ) -> Result<PathBuf, WorldStoreError> {
        let safe_key = validate_cache_key(key)?;
        let path = self.profile_file_path(safe_key);
        let bytes = serde_json::to_vec(profile)?;
        write_file_atomic(&path, &bytes, false)?;
        self.state
            .write()
            .ram_profiles
            .insert(safe_key.to_string(), profile.clone());
        Ok(path)
    }

    /// Reads an AOT [`ScenePerfProfile`] from RAM or disk in sub-millisecond time.
    pub fn get_perf_profile(&self, key: &str) -> Result<Option<ScenePerfProfile>, WorldStoreError> {
        let safe_key = validate_cache_key(key)?;
        if let Some(hit) = self.state.read().ram_profiles.get(safe_key).cloned() {
            return Ok(Some(hit));
        }
        let path = self.profile_file_path(safe_key);
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let profile: ScenePerfProfile = serde_json::from_slice(&bytes)?;
        self.state
            .write()
            .ram_profiles
            .insert(safe_key.to_string(), profile.clone());
        Ok(Some(profile))
    }

    /// Returns a snapshot of live cache hit/miss/eviction/latency telemetry.
    pub fn telemetry(&self) -> WorldCacheTelemetry {
        let state = self.state.read();
        let mut snap = state.telemetry.clone();
        snap.ram_entries = state.ram_worlds.len();
        snap.ram_bytes = state.ram_world_bytes;
        snap
    }

    /// Clears only the in-memory RAM cache (leaving disk persistence intact for cold-open tests).
    pub fn clear_ram_cache(&self) {
        let mut state = self.state.write();
        state.ram_worlds.clear();
        state.ram_shaders.clear();
        state.ram_profiles.clear();
        state.ram_world_bytes = 0;
        state.telemetry.ram_entries = 0;
        state.telemetry.ram_bytes = 0;
    }

    fn world_file_path(&self, safe_key: &str) -> PathBuf {
        self.config
            .root_dir
            .join("worlds")
            .join(format!("{safe_key}.fbworld"))
    }

    fn profile_file_path(&self, safe_key: &str) -> PathBuf {
        self.config
            .root_dir
            .join("profiles")
            .join(format!("{safe_key}.json"))
    }

    fn enforce_disk_lru(&self, keep_key: &str) -> u64 {
        let worlds_dir = self.config.root_dir.join("worlds");
        let keep_name = format!("{keep_key}.fbworld");
        let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total_bytes: u64 = 0;

        if let Ok(read_dir) = fs::read_dir(&worlds_dir) {
            for item in read_dir.flatten() {
                let path = item.path();
                if path.extension().and_then(|e| e.to_str()) != Some("fbworld") {
                    continue;
                }
                if let Ok(meta) = item.metadata() {
                    let len = meta.len();
                    total_bytes = total_bytes.saturating_add(len);
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    entries.push((path, len, mtime));
                }
            }
        }

        if total_bytes <= self.config.max_disk_bytes {
            return total_bytes;
        }

        entries.sort_by_key(|(_, _, mtime)| *mtime);
        let mut evicted_count = 0u64;
        for (path, len, _) in entries {
            if total_bytes <= self.config.max_disk_bytes {
                break;
            }
            if path.file_name().and_then(|n| n.to_str()) == Some(keep_name.as_str()) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(len);
                evicted_count = evicted_count.saturating_add(1);
            }
        }

        if evicted_count > 0 {
            let mut state = self.state.write();
            state.telemetry.evictions = state.telemetry.evictions.saturating_add(evicted_count);
        }
        total_bytes
    }
}

fn insert_ram_world(
    state: &mut StoreState,
    key: &str,
    archive: FbWorldArchive,
    max_ram_bytes: usize,
) {
    let byte_len = archive.total_bytes();
    if let Some(old) = state.ram_worlds.remove(key) {
        state.ram_world_bytes = state.ram_world_bytes.saturating_sub(old.byte_len);
    }

    while state.ram_world_bytes.saturating_add(byte_len) > max_ram_bytes
        && !state.ram_worlds.is_empty()
    {
        let victim = state
            .ram_worlds
            .iter()
            .min_by_key(|(_, entry)| entry.last_touch)
            .map(|(k, _)| k.clone());
        if let Some(victim_key) = victim {
            if let Some(removed) = state.ram_worlds.remove(&victim_key) {
                state.ram_world_bytes = state.ram_world_bytes.saturating_sub(removed.byte_len);
                state.telemetry.evictions = state.telemetry.evictions.saturating_add(1);
            }
        } else {
            break;
        }
    }

    let seq = state.touch_seq.wrapping_add(1);
    state.touch_seq = seq;
    state.ram_world_bytes = state.ram_world_bytes.saturating_add(byte_len);
    state.ram_worlds.insert(
        key.to_string(),
        RamWorldEntry {
            archive,
            byte_len,
            last_touch: seq,
        },
    );
    state.telemetry.ram_entries = state.ram_worlds.len();
    state.telemetry.ram_bytes = state.ram_world_bytes;
}

fn compute_dir_bytes(dir: &Path) -> u64 {
    let mut sum = 0u64;
    if let Ok(read_dir) = fs::read_dir(dir) {
        for item in read_dir.flatten() {
            if let Ok(meta) = item.metadata() {
                if meta.is_file() {
                    sum = sum.saturating_add(meta.len());
                }
            }
        }
    }
    sum
}

/// Validates cache keys strictly against path traversal and control characters.
pub fn validate_cache_key(raw: &str) -> Result<&str, WorldStoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(WorldStoreError::InvalidKey(raw.to_string()));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(WorldStoreError::InvalidKey(raw.to_string()));
    }
    let ok = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !ok {
        return Err(WorldStoreError::InvalidKey(raw.to_string()));
    }
    Ok(trimmed)
}
