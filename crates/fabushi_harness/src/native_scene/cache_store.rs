//! Persistent bounded disk + RAM LRU cache for AOT `.fbscene` Native 3D bundles.
//!
//! Resolves `~/.fabushi/cache/native_scenes/` via [`crate::brand::BrandConfigPaths`] (with
//! read-only legacy fallback probes), enforces strict fail-closed cache key sanitization,
//! and persists bundles crash-safely via [`crate::atomic_io::write_file_atomic`].

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

use super::bundle_codec::{OwnedNativeSceneBundle, encode_fbscene_bundle};
use super::bundle_format::{AlignedSceneBytes, MAX_FBSCENE_BUNDLE_BYTES, SceneBundleError};
use super::world_baker::{bake_flagship_native_scene, bake_native_scene_from_fapp_bytes};

/// Canonical relative directory under `~/.fabushi/` storing pre-baked `.fbscene` bundles.
pub const NATIVE_SCENE_CACHE_REL_DIR: &str = "cache/native_scenes";
/// Bump whenever baked flagship geometry/texture schema changes so stale disk files auto-miss.
pub const NATIVE_SCENE_BAKER_EPOCH: &str = "v1";

pub const DEFAULT_NATIVE_SCENE_RAM_MAX_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_NATIVE_SCENE_RAM_MAX_ENTRIES: usize = 16;
pub const DEFAULT_NATIVE_SCENE_DISK_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_NATIVE_SCENE_DISK_MAX_ENTRIES: usize = 64;

/// Capacity budgets for [`NativeSceneCacheStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeSceneCacheLimits {
    pub max_ram_bytes: usize,
    pub max_ram_entries: usize,
    pub max_disk_bytes: u64,
    pub max_disk_entries: usize,
}

impl Default for NativeSceneCacheLimits {
    fn default() -> Self {
        Self {
            max_ram_bytes: DEFAULT_NATIVE_SCENE_RAM_MAX_BYTES,
            max_ram_entries: DEFAULT_NATIVE_SCENE_RAM_MAX_ENTRIES,
            max_disk_bytes: DEFAULT_NATIVE_SCENE_DISK_MAX_BYTES,
            max_disk_entries: DEFAULT_NATIVE_SCENE_DISK_MAX_ENTRIES,
        }
    }
}

struct RamCacheEntry {
    bundle: Arc<OwnedNativeSceneBundle>,
    byte_len: usize,
    last_tick: u64,
}

#[derive(Default)]
struct RamCacheState {
    entries: HashMap<String, RamCacheEntry>,
    total_bytes: usize,
}

/// Validates and normalizes a scene cache key into a strict `[a-z0-9_-]{1,64}` stem.
///
/// Fails closed on empty keys, path separators (`/`, `\`), parent traversal (`..`), dots-only,
/// NUL bytes, or non-ASCII characters.
pub fn sanitize_native_scene_cache_key(raw: &str) -> Result<String, SceneBundleError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SceneBundleError::InvalidCacheKey {
            key: raw.to_string(),
            reason: "cache key cannot be empty".to_string(),
        });
    }
    if trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.starts_with('.')
    {
        return Err(SceneBundleError::InvalidCacheKey {
            key: raw.to_string(),
            reason: "path traversal or separator characters are forbidden".to_string(),
        });
    }
    let mut out = String::with_capacity(trimmed.len().min(64));
    let mut prev_sep = false;
    for ch in trimmed.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if matches!(ch, '-' | '_' | '.') {
            if !out.is_empty() && !prev_sep {
                out.push('-');
                prev_sep = true;
            }
        } else {
            return Err(SceneBundleError::InvalidCacheKey {
                key: raw.to_string(),
                reason: format!("disallowed character `{ch}` in cache key"),
            });
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return Err(SceneBundleError::InvalidCacheKey {
            key: raw.to_string(),
            reason: "cache key contains no ASCII alphanumeric characters".to_string(),
        });
    }
    Ok(out)
}

/// Thread-safe bounded RAM + persistent `~/.fabushi/cache/native_scenes/` store for `.fbscene` bundles.
pub struct NativeSceneCacheStore {
    brand_paths: BrandConfigPaths,
    write_dir: PathBuf,
    limits: NativeSceneCacheLimits,
    clock: AtomicU64,
    ram: Mutex<RamCacheState>,
}

impl std::fmt::Debug for NativeSceneCacheStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ram = self.ram.lock();
        f.debug_struct("NativeSceneCacheStore")
            .field("write_dir", &self.write_dir)
            .field("limits", &self.limits)
            .field("ram_entries", &ram.entries.len())
            .field("ram_bytes", &ram.total_bytes)
            .finish()
    }
}

impl NativeSceneCacheStore {
    /// Opens a cache store using canonical `BrandConfigPaths::detect()` (`~/.fabushi/cache/native_scenes`).
    pub fn open_default() -> Result<Self, SceneBundleError> {
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            SceneBundleError::Io("unable to detect HOME / FABUSHI_CONFIG_DIR".to_string())
        })?;
        Self::for_brand_paths(paths, NativeSceneCacheLimits::default())
    }

    /// Opens a cache store anchored at an explicit `BrandConfigPaths` and capacity budget.
    pub fn for_brand_paths(
        brand_paths: BrandConfigPaths,
        limits: NativeSceneCacheLimits,
    ) -> Result<Self, SceneBundleError> {
        let write_dir = brand_paths
            .primary_file_for_write_checked(NATIVE_SCENE_CACHE_REL_DIR)
            .map_err(SceneBundleError::Io)?;
        fs::create_dir_all(&write_dir).map_err(|e| SceneBundleError::Io(e.to_string()))?;
        Ok(Self {
            brand_paths,
            write_dir,
            limits,
            clock: AtomicU64::new(1),
            ram: Mutex::new(RamCacheState::default()),
        })
    }

    pub fn write_dir(&self) -> &Path {
        &self.write_dir
    }

    pub fn limits(&self) -> NativeSceneCacheLimits {
        self.limits
    }

    pub fn ram_stats(&self) -> (usize, usize) {
        let ram = self.ram.lock();
        (ram.entries.len(), ram.total_bytes)
    }

    fn filename_for_clean_key(clean_key: &str) -> String {
        format!("{clean_key}-{NATIVE_SCENE_BAKER_EPOCH}.fbscene")
    }

    /// Looks up `key` in L1 RAM LRU, falling back to L2 `~/.fabushi/cache/native_scenes/`
    /// (and read-only legacy brand paths) with full SHA-256 verification.
    pub fn get(&self, key: &str) -> Result<Option<Arc<OwnedNativeSceneBundle>>, SceneBundleError> {
        let clean_key = sanitize_native_scene_cache_key(key)?;
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);

        {
            let mut ram = self.ram.lock();
            if let Some(hit) = ram.entries.get_mut(&clean_key) {
                hit.last_tick = tick;
                return Ok(Some(Arc::clone(&hit.bundle)));
            }
        }

        let rel_file = format!(
            "{NATIVE_SCENE_CACHE_REL_DIR}/{}",
            Self::filename_for_clean_key(&clean_key)
        );
        let Some(resolved) = self.brand_paths.resolve_existing(&rel_file) else {
            return Ok(None);
        };

        let meta = match fs::metadata(&resolved.path) {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };
        if meta.len() > MAX_FBSCENE_BUNDLE_BYTES as u64 {
            return Ok(None);
        }
        let raw = match fs::read(&resolved.path) {
            Ok(b) => b,
            Err(_) => return Ok(None),
        };
        let aligned = AlignedSceneBytes::from_slice(&raw);
        match OwnedNativeSceneBundle::from_aligned_bytes(aligned, true) {
            Ok(parsed) => {
                let arc = Arc::new(parsed);
                self.insert_ram(clean_key, Arc::clone(&arc));
                Ok(Some(arc))
            }
            Err(_) => {
                // Corrupt file in primary cache: quarantine/remove best-effort (never touch legacy!).
                if !resolved.is_legacy() {
                    let _ = fs::remove_file(&resolved.path);
                }
                Ok(None)
            }
        }
    }

    /// Atomically persists a verified `.fbscene` bundle to `~/.fabushi/cache/native_scenes/`
    /// and promotes it into the L1 RAM LRU cache.
    pub fn put(
        &self,
        key: &str,
        aligned_bytes: AlignedSceneBytes,
    ) -> Result<Arc<OwnedNativeSceneBundle>, SceneBundleError> {
        let clean_key = sanitize_native_scene_cache_key(key)?;
        let byte_len = aligned_bytes.len();
        if byte_len as u64 > self.limits.max_disk_bytes || byte_len > MAX_FBSCENE_BUNDLE_BYTES {
            return Err(SceneBundleError::BundleTooLarge {
                actual: byte_len,
                max: (self.limits.max_disk_bytes as usize).min(MAX_FBSCENE_BUNDLE_BYTES),
            });
        }
        let parsed = Arc::new(OwnedNativeSceneBundle::from_aligned_bytes(
            aligned_bytes.clone(),
            true,
        )?);
        let target = self
            .write_dir
            .join(Self::filename_for_clean_key(&clean_key));
        write_file_atomic(&target, aligned_bytes.as_bytes(), false)
            .map_err(|e| SceneBundleError::Io(e.to_string()))?;
        self.enforce_disk_budget(&target);
        self.insert_ram(clean_key, Arc::clone(&parsed));
        Ok(parsed)
    }

    /// Returns a cached flagship 3D scene bundle or bakes & atomically persists it on cold miss.
    pub fn get_or_bake_flagship(
        &self,
        slug_or_app_id: &str,
    ) -> Result<Arc<OwnedNativeSceneBundle>, SceneBundleError> {
        let canonical = super::world_baker::canonical_flagship_slug(slug_or_app_id);
        let key = sanitize_native_scene_cache_key(canonical)?;
        if let Some(hit) = self.get(&key)? {
            return Ok(hit);
        }
        let baked = bake_flagship_native_scene(canonical)?;
        let encoded = encode_fbscene_bundle(&baked)?;
        self.put(&key, encoded)
    }

    /// Returns a cached `.fapp`-derived `.fbscene` bundle or bakes & persists it from `.fapp` ZIP bytes.
    pub fn get_or_bake_fapp_bytes(
        &self,
        cache_key: &str,
        fapp_zip_bytes: &[u8],
    ) -> Result<Arc<OwnedNativeSceneBundle>, SceneBundleError> {
        let key = sanitize_native_scene_cache_key(cache_key)?;
        if let Some(hit) = self.get(&key)? {
            return Ok(hit);
        }
        let baked = bake_native_scene_from_fapp_bytes(fapp_zip_bytes)?;
        let encoded = encode_fbscene_bundle(&baked)?;
        self.put(&key, encoded)
    }

    fn insert_ram(&self, clean_key: String, bundle: Arc<OwnedNativeSceneBundle>) {
        let byte_len = bundle.aligned_bytes().len();
        if byte_len > self.limits.max_ram_bytes || self.limits.max_ram_entries == 0 {
            return;
        }
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut ram = self.ram.lock();
        if let Some(prev) = ram.entries.remove(&clean_key) {
            ram.total_bytes = ram.total_bytes.saturating_sub(prev.byte_len);
        }
        while (!ram.entries.is_empty())
            && (ram.entries.len() >= self.limits.max_ram_entries
                || ram.total_bytes + byte_len > self.limits.max_ram_bytes)
        {
            let Some(victim_key) = ram
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = ram.entries.remove(&victim_key) {
                ram.total_bytes = ram.total_bytes.saturating_sub(removed.byte_len);
            }
        }
        ram.total_bytes += byte_len;
        ram.entries.insert(
            clean_key,
            RamCacheEntry {
                bundle,
                byte_len,
                last_tick: tick,
            },
        );
    }

    fn enforce_disk_budget(&self, just_written: &Path) {
        let Ok(read_dir) = fs::read_dir(&self.write_dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
        let mut total_bytes = 0u64;
        for entry in read_dir.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.ends_with(".fbscene") || name_str.starts_with('.') {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    let len = meta.len();
                    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                    total_bytes = total_bytes.saturating_add(len);
                    files.push((path, len, mtime));
                }
            }
        }
        if files.len() <= self.limits.max_disk_entries && total_bytes <= self.limits.max_disk_bytes
        {
            return;
        }
        files.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in files {
            if path == just_written {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(len);
            }
            if total_bytes <= self.limits.max_disk_bytes {
                let remaining = fs::read_dir(&self.write_dir)
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| e.file_name().to_string_lossy().ends_with(".fbscene"))
                            .count()
                    })
                    .unwrap_or(0);
                if remaining <= self.limits.max_disk_entries {
                    break;
                }
            }
        }
    }
}
