//! Bounded RAM LRU + atomic disk cache and honest manifest resolver for `.fworld` v2 worlds.
//!
//! Resolves local cache directory under `~/.fabushi/cache/fworlds/` via [`BrandConfigPaths`],
//! scans bundled/dev `assets/market_worlds/` (plus `FABUSHI_MARKET_WORLDS_DIR` and macOS
//! `.app/Contents/Resources/market_worlds`), rejects path traversal, verifies SHA-256 before
//! atomic persistence via [`crate::atomic_io::write_file_atomic`], and keeps `[N-1, N, N+1, N+2]`
//! hot in RAM without touching GPU FBO memory.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use sha2::{Digest, Sha256};

use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

use super::codec::OwnedFWorld;
use super::format::{
    FBWORLD_MAX_COMPRESSED_BYTES, FWorldError, FWorldManifest, FWorldManifestEntry,
};

/// Default maximum number of decoded worlds retained in RAM (`[N-1, N, N+1, N+2]`).
pub const DEFAULT_MAX_CACHED_WORLDS: usize = 4;
/// Default maximum RAM budget for cached decoded worlds (256 MiB).
pub const DEFAULT_MAX_CACHED_RAM_BYTES: usize = 256 * 1024 * 1024;
/// Maximum byte length of a valid `.fworld` slug.
const MAX_SLUG_LEN: usize = 96;

/// Built-in compiled `.fworld` manifest embedded at compile time so fresh packaged installs
/// (DMG/EXE/AppImage without bundled 60 MB `.fworld` payloads) discover all compiled worlds and
/// their exact SHA-256 digests at millisecond 0 before remote manifest sync completes.
///
/// Entries are cleanly superseded whenever a local disk `manifest.json` or remote
/// `/api/v1/fabushi/worlds/manifest` payload arrives.
pub const BUILTIN_FWORLD_MANIFEST_JSON: &[u8] =
    include_bytes!("../../../../assets/market_worlds/manifest.json");

/// Parses the compile-time embedded [`BUILTIN_FWORLD_MANIFEST_JSON`] manifest.
pub fn builtin_fworld_manifest() -> FWorldManifest {
    FWorldManifest::from_json_bytes(BUILTIN_FWORLD_MANIFEST_JSON).unwrap_or_default()
}

/// Snapshot of [`FWorldStore`] in-memory LRU statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FWorldCacheStats {
    pub cached_worlds: usize,
    pub cached_ram_bytes: usize,
    pub max_worlds: usize,
    pub max_ram_bytes: usize,
}

/// Strictly validates a `.fworld` slug against path traversal and unsafe filesystem characters.
///
/// Accepts lowercase ASCII `[a-z0-9][a-z0-9_-]{0,95}` (rejecting `..`, `/`, `\`, NUL, dots,
/// and whitespace). Returns the normalized lowercase slug.
pub fn validate_fworld_slug(raw: &str) -> Result<String, FWorldError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SLUG_LEN {
        return Err(FWorldError::InvalidSlug(raw.to_string()));
    }
    if trimmed.contains('\0')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('.')
    {
        return Err(FWorldError::InvalidSlug(raw.to_string()));
    }
    let lower = trimmed.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(FWorldError::InvalidSlug(raw.to_string()));
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(FWorldError::InvalidSlug(raw.to_string()));
    }
    Ok(lower)
}

/// Returns read-only search directories for bundled/deployed `.fworld` assets in priority order:
/// 1. `FABUSHI_MARKET_WORLDS_DIR` environment variable
/// 2. macOS `.app/Contents/Resources/market_worlds` & `<exe_dir>/{market_worlds,assets/market_worlds}`
/// 3. `./assets/market_worlds` (plus workspace ancestor traversal for dev/cargo runs)
/// 4. `/opt/fabushi/market_worlds`
pub fn default_market_worlds_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.is_dir() && !dirs.iter().any(|existing| existing == &p) {
            dirs.push(p);
        }
    };

    if let Ok(raw) = std::env::var("FABUSHI_MARKET_WORLDS_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            push_unique(PathBuf::from(trimmed));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            // macOS `.app/Contents/MacOS/<bin>` -> `.app/Contents/Resources/market_worlds`
            if let Some(contents_dir) = exe_dir.parent() {
                push_unique(contents_dir.join("Resources").join("market_worlds"));
            }
            push_unique(exe_dir.join("market_worlds"));
            push_unique(exe_dir.join("assets").join("market_worlds"));
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        let mut cursor = Some(cwd.as_path());
        for _ in 0..5 {
            if let Some(dir) = cursor {
                push_unique(dir.join("assets").join("market_worlds"));
                cursor = dir.parent();
            } else {
                break;
            }
        }
    }

    push_unique(PathBuf::from("/opt/fabushi/market_worlds"));
    dirs
}

struct CachedWorldEntry {
    slug: String,
    world: Arc<OwnedFWorld>,
    ram_bytes: usize,
}

struct LruCacheState {
    entries: VecDeque<CachedWorldEntry>,
    total_ram_bytes: usize,
    max_worlds: usize,
    max_ram_bytes: usize,
}

impl LruCacheState {
    fn new(max_worlds: usize, max_ram_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            total_ram_bytes: 0,
            max_worlds: max_worlds.max(1),
            max_ram_bytes: max_ram_bytes.max(1024 * 1024),
        }
    }

    fn get(&mut self, slug: &str) -> Option<Arc<OwnedFWorld>> {
        let pos = self.entries.iter().position(|e| e.slug == slug)?;
        let entry = self.entries.remove(pos)?;
        let world = Arc::clone(&entry.world);
        self.entries.push_back(entry);
        Some(world)
    }

    fn insert(&mut self, slug: String, world: Arc<OwnedFWorld>) {
        if let Some(pos) = self.entries.iter().position(|e| e.slug == slug) {
            if let Some(old) = self.entries.remove(pos) {
                self.total_ram_bytes = self.total_ram_bytes.saturating_sub(old.ram_bytes);
            }
        }
        let ram_bytes = world.estimated_ram_bytes();
        self.entries.push_back(CachedWorldEntry {
            slug,
            world,
            ram_bytes,
        });
        self.total_ram_bytes = self.total_ram_bytes.saturating_add(ram_bytes);

        while self.entries.len() > self.max_worlds
            || (self.entries.len() > 1 && self.total_ram_bytes > self.max_ram_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_ram_bytes = self.total_ram_bytes.saturating_sub(evicted.ram_bytes);
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_ram_bytes = 0;
    }
}

struct FWorldStoreInner {
    cache_dir: Option<PathBuf>,
    search_dirs: Vec<PathBuf>,
    lru: Mutex<LruCacheState>,
    /// Verified manifest entries keyed by normalized slug (union of local bundled + remote manifests).
    manifest_by_slug: RwLock<BTreeMap<String, FWorldManifestEntry>>,
    /// Reverse lookup from lowercase `app_id` -> normalized slug.
    slug_by_app_id: RwLock<BTreeMap<String, String>>,
}

/// Thread-safe `.fworld` v2 asset resolver, atomic disk cache, and bounded RAM LRU store.
#[derive(Clone)]
pub struct FWorldStore {
    inner: Arc<FWorldStoreInner>,
}

impl std::fmt::Debug for FWorldStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FWorldStore")
            .field("cache_dir", &self.inner.cache_dir)
            .field("search_dirs", &self.inner.search_dirs)
            .field("stats", &self.cache_stats())
            .finish()
    }
}

impl FWorldStore {
    /// Opens the default store backed by `~/.fabushi/cache/fworlds/` and bundled search directories.
    pub fn open_default() -> Self {
        let cache_dir = BrandConfigPaths::detect()
            .map(|paths| paths.primary_file_for_write("cache/fworlds"));
        let search_dirs = default_market_worlds_search_dirs();
        Self::with_limits(
            cache_dir,
            search_dirs,
            DEFAULT_MAX_CACHED_WORLDS,
            DEFAULT_MAX_CACHED_RAM_BYTES,
        )
    }

    /// Creates a store with explicit cache & read-only search directories (useful for tests).
    pub fn with_dirs(cache_dir: Option<PathBuf>, search_dirs: Vec<PathBuf>) -> Self {
        Self::with_limits(
            cache_dir,
            search_dirs,
            DEFAULT_MAX_CACHED_WORLDS,
            DEFAULT_MAX_CACHED_RAM_BYTES,
        )
    }

    /// Creates a store with explicit directories and custom RAM LRU limits.
    pub fn with_limits(
        cache_dir: Option<PathBuf>,
        search_dirs: Vec<PathBuf>,
        max_worlds: usize,
        max_ram_bytes: usize,
    ) -> Self {
        let store = Self {
            inner: Arc::new(FWorldStoreInner {
                cache_dir,
                search_dirs,
                lru: Mutex::new(LruCacheState::new(max_worlds, max_ram_bytes)),
                manifest_by_slug: RwLock::new(BTreeMap::new()),
                slug_by_app_id: RwLock::new(BTreeMap::new()),
            }),
        };
        if let Ok(builtin) = FWorldManifest::from_json_bytes(BUILTIN_FWORLD_MANIFEST_JSON) {
            store.merge_manifest(builtin);
        }
        store.reload_local_manifests();
        store
    }

    #[inline]
    pub fn cache_dir(&self) -> Option<&Path> {
        self.inner.cache_dir.as_deref()
    }

    #[inline]
    pub fn search_dirs(&self) -> &[PathBuf] {
        &self.inner.search_dirs
    }

    /// Re-scans `manifest.json` across search dirs and cache dir without erasing remote entries.
    pub fn reload_local_manifests(&self) {
        let mut dirs: Vec<&Path> = self.inner.search_dirs.iter().map(PathBuf::as_path).collect();
        if let Some(cache) = self.inner.cache_dir.as_deref() {
            dirs.push(cache);
        }
        for dir in dirs {
            let manifest_path = dir.join("manifest.json");
            if let Ok(bytes) = read_non_symlink_bounded(&manifest_path, 4 * 1024 * 1024) {
                if let Ok(parsed) = FWorldManifest::from_json_bytes(&bytes) {
                    self.merge_manifest(parsed);
                }
            }
        }
    }

    /// Registers a verified remote manifest (fetched from `GET /api/v1/fabushi/worlds/manifest`).
    pub fn register_remote_manifest(&self, manifest: FWorldManifest) {
        self.merge_manifest(manifest);
    }

    fn merge_manifest(&self, manifest: FWorldManifest) {
        let mut by_slug = self.inner.manifest_by_slug.write();
        let mut by_app_id = self.inner.slug_by_app_id.write();
        for mut entry in manifest.worlds {
            let Ok(clean_slug) = validate_fworld_slug(&entry.slug) else {
                continue;
            };
            entry.slug = clean_slug.clone();
            if !entry.app_id.trim().is_empty() {
                by_app_id.insert(entry.app_id.trim().to_ascii_lowercase(), clean_slug.clone());
            }
            by_slug.insert(clean_slug, entry);
        }
    }

    /// Returns the verified `.fworld` slug matching `(app_id, slug)` ONLY when an actual
    /// `.fworld` exists in a verified local/remote manifest or on local disk.
    ///
    /// Never fabricates a `.fworld` match for non-compiled items (e.g. UI miniapps or 2D games).
    pub fn resolve_fworld_slug_for_item(&self, app_id: &str, slug: &str) -> Option<String> {
        let app_key = app_id.trim().to_ascii_lowercase();
        let slug_clean = validate_fworld_slug(slug).ok();
        let app_tail_slug = app_key
            .rsplit('.')
            .next()
            .and_then(|tail| validate_fworld_slug(tail).ok());

        // 1. Exact match in verified manifest (local or cloud).
        {
            let by_app = self.inner.slug_by_app_id.read();
            if !app_key.is_empty() {
                if let Some(found) = by_app.get(&app_key) {
                    return Some(found.clone());
                }
            }
            let by_slug = self.inner.manifest_by_slug.read();
            if let Some(ref s) = slug_clean {
                if by_slug.contains_key(s) {
                    return Some(s.clone());
                }
            }
            if let Some(ref tail) = app_tail_slug {
                if by_slug.contains_key(tail) {
                    return Some(tail.clone());
                }
            }
        }

        // 2. Actual `.fworld` file present on local disk (cache or bundled search dirs).
        if let Some(ref s) = slug_clean {
            if self.local_fworld_path(s).is_some() {
                return Some(s.clone());
            }
        }
        if let Some(ref tail) = app_tail_slug {
            if self.local_fworld_path(tail).is_some() {
                return Some(tail.clone());
            }
        }

        None
    }

    /// Returns `true` if `{slug}.fworld` exists locally (either in cache or bundled search dirs).
    pub fn has_local_fworld(&self, slug: &str) -> bool {
        self.local_fworld_path(slug).is_some()
    }

    /// Resolves the on-disk path of `{slug}.fworld` (rejecting path traversal & symlinks).
    pub fn local_fworld_path(&self, slug: &str) -> Option<PathBuf> {
        let clean = validate_fworld_slug(slug).ok()?;
        let file_name = format!("{clean}.fworld");

        // Explicit `FABUSHI_MARKET_WORLDS_DIR` override (first search dir when env is set) or cache.
        if std::env::var("FABUSHI_MARKET_WORLDS_DIR")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            if let Some(first_dir) = self.inner.search_dirs.first() {
                let candidate = first_dir.join(&file_name);
                if is_regular_nonempty_file(&candidate) {
                    return Some(candidate);
                }
            }
        }

        if let Some(cache) = self.inner.cache_dir.as_deref() {
            let candidate = cache.join(&file_name);
            if is_regular_nonempty_file(&candidate) {
                return Some(candidate);
            }
        }

        for dir in &self.inner.search_dirs {
            let candidate = dir.join(&file_name);
            if is_regular_nonempty_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Looks up a manifest entry by slug.
    pub fn manifest_entry(&self, slug: &str) -> Option<FWorldManifestEntry> {
        let clean = validate_fworld_slug(slug).ok()?;
        self.inner.manifest_by_slug.read().get(&clean).cloned()
    }

    /// Returns all known manifest entries sorted by slug.
    pub fn list_available_entries(&self) -> Vec<FWorldManifestEntry> {
        self.inner
            .manifest_by_slug
            .read()
            .values()
            .cloned()
            .collect()
    }

    /// Fast RAM-only LRU lookup (touches recency without performing disk I/O).
    pub fn get_cached(&self, slug: &str) -> Option<Arc<OwnedFWorld>> {
        let clean = validate_fworld_slug(slug).ok()?;
        self.inner.lru.lock().get(&clean)
    }

    /// Loads, verifies (SHA-256 + `FBWLD002` bounds), caches in RAM LRU, and returns `Arc<OwnedFWorld>`.
    pub fn load_world(&self, slug: &str) -> Result<Arc<OwnedFWorld>, FWorldError> {
        let clean = validate_fworld_slug(slug)?;
        if let Some(hit) = self.inner.lru.lock().get(&clean) {
            return Ok(hit);
        }
        let path = self
            .local_fworld_path(&clean)
            .ok_or_else(|| FWorldError::NotFound(clean.clone()))?;
        let bytes = read_non_symlink_bounded(&path, FBWORLD_MAX_COMPRESSED_BYTES)?;
        let expected_file_sha = self
            .inner
            .manifest_by_slug
            .read()
            .get(&clean)
            .map(|e| e.sha256.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64);
        if let Some(expected) = expected_file_sha {
            let actual = hex::encode(Sha256::digest(&bytes));
            if actual != expected {
                return Err(FWorldError::Sha256Mismatch { expected, actual });
            }
        }
        let world = Arc::new(OwnedFWorld::from_zstd_bytes(&bytes, true)?);
        self.inner.lru.lock().insert(clean, Arc::clone(&world));
        Ok(world)
    }

    /// Verifies downloaded `.fworld` zstd bytes (optional compressed SHA-256 + inner `FBWLD002`
    /// SHA-256 and structural validation), persists atomically under `~/.fabushi/cache/fworlds/`,
    /// and caches the parsed [`OwnedFWorld`] in the RAM LRU.
    pub fn store_downloaded_world(
        &self,
        slug: &str,
        compressed_zstd_bytes: &[u8],
        expected_sha256: Option<&str>,
    ) -> Result<Arc<OwnedFWorld>, FWorldError> {
        let clean = validate_fworld_slug(slug)?;
        if compressed_zstd_bytes.len() > FBWORLD_MAX_COMPRESSED_BYTES {
            return Err(FWorldError::CompressedTooLarge {
                limit: FBWORLD_MAX_COMPRESSED_BYTES,
            });
        }
        if let Some(expected_raw) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
            let expected = expected_raw.to_ascii_lowercase();
            let actual = hex::encode(Sha256::digest(compressed_zstd_bytes));
            if actual != expected {
                return Err(FWorldError::Sha256Mismatch { expected, actual });
            }
        }

        // Verify decompression + inner SHA-256 BEFORE touching disk.
        let world = Arc::new(OwnedFWorld::from_zstd_bytes(compressed_zstd_bytes, true)?);

        if let Some(cache_dir) = self.inner.cache_dir.as_deref() {
            let dest = cache_dir.join(format!("{clean}.fworld"));
            write_file_atomic(&dest, compressed_zstd_bytes, false)?;
        }

        self.inner.lru.lock().insert(clean, Arc::clone(&world));
        Ok(world)
    }

    /// Returns current bounded RAM LRU occupancy metrics.
    pub fn cache_stats(&self) -> FWorldCacheStats {
        let lru = self.inner.lru.lock();
        FWorldCacheStats {
            cached_worlds: lru.entries.len(),
            cached_ram_bytes: lru.total_ram_bytes,
            max_worlds: lru.max_worlds,
            max_ram_bytes: lru.max_ram_bytes,
        }
    }

    /// Evicts all worlds from the in-memory RAM LRU (on-disk cache remains intact).
    pub fn evict_all(&self) {
        self.inner.lru.lock().clear();
    }
}

fn is_regular_nonempty_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_file() && meta.len() > 0,
        Err(_) => false,
    }
}

fn read_non_symlink_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, FWorldError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(FWorldError::NotFound(path.display().to_string()));
    }
    if meta.len() > max_bytes as u64 {
        return Err(FWorldError::CompressedTooLarge { limit: max_bytes });
    }
    Ok(fs::read(path)?)
}
