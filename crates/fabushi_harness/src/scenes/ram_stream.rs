//! Bounded RAM mount store (`64 MiB` LRU) for Swipe Feed `.fapp` streaming playback.
//!
//! Cooperates with [`super::ram_stream_hydrate`] (single-RTT multi-file ZIP mount + singleflight
//! upgrade) and [`super::disk_cache::SceneDiskCache`] (bounded persistent disk cache) while
//! protecting pinned active & next-slot mounts from LRU eviction.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use axum::body::Bytes;
use parking_lot::{Mutex, RwLock};

use crate::apps::infer_mime_type;
use crate::apps::interactive_spec::InteractivePluginSpec;
use crate::apps::manifest::{FabushiAppManifestV1, is_valid_app_id, validate_safe_archive_rel_path};
use crate::apps::package::{
    FappVerificationPolicy, VerifiedFappPackage, inspect_and_verify_fapp, sha256_hex,
    unpack_trusted_cached_fapp,
};

use super::disk_cache::{SceneDiskCache, SceneDiskCacheKey};
use super::fapp_serve_helpers::{
    SceneRuntimeCapability, build_fapp_loopback_csp, default_fapp_loopback_csp,
    detect_scene_runtime_capability, detect_scene_runtime_capability_with_interactive,
    resolve_effective_fapp_playback, resolve_effective_playback_from_interactive,
    tour_hint_from_interactive, tour_hint_from_manifest,
};
use super::poster_cache::ScenePosterCache;
pub(super) use super::ram_stream_hydrate::schedule_fapp_aot_preprepare;
pub use super::ram_stream_hydrate::{
    BIDIRECTIONAL_PREHYDRATE_WINDOW, MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES, RamFetchedFappArchive,
    RemoteFappArchiveFetcher, RemoteFappMountRequest, bidirectional_neighbor_indices,
    select_bidirectional_window, should_prefer_single_rtt_archive,
};
use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::SceneTourBridgeHint;

/// Hard RAM ceiling for ephemeral Swipe Feed apps (128 MiB).
pub const MAX_RAM_FAPP_STORE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum number of simultaneously mounted ephemeral feed apps in RAM.
pub const MAX_RAM_FAPP_ENTRIES: usize = 64;
/// Maximum single lazily-streamed sub-asset size (16 MiB).
pub const MAX_RAM_STREAM_ASSET_BYTES: usize = 16 * 1024 * 1024;
const MAX_PINNED_RAM_APPS: usize = 8;

/// Asset payload returned by a lazy remote `/api/v1/fabushi/apps/stream/{app_id}/{ver}/{rel}` callback.
#[derive(Debug, Clone)]
pub struct RamStreamedAsset {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
    pub sha256: Option<String>,
}

/// Async lazy sub-asset fetcher invoked when a multi-file streamed app requests a sub-asset not yet in RAM.
pub type RemoteStreamAssetFetcher = Arc<
    dyn Fn(String, String, String) -> Pin<Box<dyn Future<Output = Result<Option<RamStreamedAsset>, String>> + Send>>
        + Send
        + Sync,
>;

/// Input specification for [`RamFappMountStore::mount_ram_stream_index`].
pub struct RamStreamMountSpec {
    pub app_id: String,
    pub version: String,
    pub slug: String,
    pub package_sha256: String,
    pub entry_rel_path: String,
    pub html_bytes: Vec<u8>,
    pub html_sha256: Option<String>,
    pub manifest: Option<FabushiAppManifestV1>,
    pub interactive: Option<InteractivePluginSpec>,
    pub category: Option<String>,
    pub remote_fetcher: Option<RemoteStreamAssetFetcher>,
}

/// Summary returned after mounting a feed app in RAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamMountedAppSummary {
    pub app_id: String,
    pub version: String,
    pub slug: String,
    pub package_sha256: String,
    pub entry_rel_path: String,
    pub total_bytes: usize,
}

/// Zero-copy verified asset held inside a [`RamMountedApp`].
#[derive(Debug, Clone)]
pub struct RamMountedAsset {
    pub rel_path: String,
    pub bytes: Bytes,
    pub mime_type: String,
    pub sha256: String,
}

/// Single ephemeral Swipe Feed app mounted purely in RAM.
pub struct RamMountedApp {
    pub app_id: String,
    pub version: String,
    pub slug: String,
    pub package_sha256: String,
    pub entry_rel_path: String,
    pub manifest: Option<FabushiAppManifestV1>,
    pub interactive: Option<InteractivePluginSpec>,
    pub category: Option<String>,
    remote_fetcher: Option<RemoteStreamAssetFetcher>,
    pub(super) assets: RwLock<HashMap<String, RamMountedAsset>>,
    pub(super) total_bytes: AtomicUsize,
    last_used_tick: AtomicU64,
    pub(super) archive_upgrade_attempted: AtomicBool,
    pub(super) archive_upgrade_lock: tokio::sync::Mutex<()>,
}

impl RamMountedApp {
    pub fn total_bytes(&self) -> usize { self.total_bytes.load(Ordering::Relaxed) }
    pub fn asset_count(&self) -> usize { self.assets.read().len() }
    pub fn summary(&self) -> RamMountedAppSummary {
        RamMountedAppSummary {
            app_id: self.app_id.clone(),
            version: self.version.clone(),
            slug: self.slug.clone(),
            package_sha256: self.package_sha256.clone(),
            entry_rel_path: self.entry_rel_path.clone(),
            total_bytes: self.total_bytes(),
        }
    }
    pub fn csp_header(&self) -> String {
        self.manifest
            .as_ref()
            .map(build_fapp_loopback_csp)
            .unwrap_or_else(|| default_fapp_loopback_csp().to_string())
    }
    pub fn tour_hint(&self) -> Option<SceneTourBridgeHint> {
        match &self.manifest {
            Some(m) => tour_hint_from_manifest(m),
            None => tour_hint_from_interactive(self.interactive.as_ref()),
        }
    }
    pub fn is_playable_game(&self) -> bool {
        self.manifest
            .as_ref()
            .and_then(|m| m.interactive.as_ref())
            .or(self.interactive.as_ref())
            .is_some_and(|i| i.asset_kind.is_game())
            || self.manifest.as_ref().is_some_and(|m| m.category.eq_ignore_ascii_case("game"))
            || self.category.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("game"))
    }
    pub fn resolve_playback(&self, q_int: Option<&str>, q_auto: Option<&str>) -> (SceneInteractionMode, bool) {
        match &self.manifest {
            Some(m) => resolve_effective_fapp_playback(m, q_int, q_auto),
            None => resolve_effective_playback_from_interactive(self.interactive.as_ref(), q_int, q_auto),
        }
    }
    pub fn detect_capability(&self, raw_html: &str) -> SceneRuntimeCapability {
        match &self.manifest {
            Some(m) => detect_scene_runtime_capability(raw_html, Some(m)),
            None => detect_scene_runtime_capability_with_interactive(
                raw_html,
                self.interactive.as_ref(),
                self.category.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("game")),
                false,
            ),
        }
    }
    pub fn entry_asset(&self) -> Option<RamMountedAsset> { self.resolve_local_asset(&self.entry_rel_path) }
    pub fn cover_rel_path(&self) -> Option<&str> {
        self.manifest
            .as_ref()
            .and_then(|m| m.interactive.as_ref().and_then(|i| i.cover_asset.as_deref()).or(m.icon.as_deref()))
            .or_else(|| self.interactive.as_ref().and_then(|i| i.cover_asset.as_deref()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    pub fn resolve_local_asset(&self, rel_path: &str) -> Option<RamMountedAsset> {
        let clean = validate_safe_archive_rel_path(rel_path).ok()?;
        let map = self.assets.read();
        if let Some(hit) = map.get(&clean) { return Some(hit.clone()); }
        if let Some((parent, _)) = self.entry_rel_path.rsplit_once('/')
            && !parent.is_empty()
            && !clean
                .strip_prefix(parent)
                .is_some_and(|rest| rest.starts_with('/'))
            && let Some(hit) = map.get(&format!("{parent}/{clean}"))
        {
            return Some(hit.clone());
        }
        if !clean.starts_with("ui/web/") && let Some(hit) = map.get(&format!("ui/web/{clean}")) {
            return Some(hit.clone());
        }
        None
    }

    fn insert_asset(&self, clean: String, bytes: Vec<u8>, mime_type: String, sha256: String, store: &RamFappMountStore) -> RamMountedAsset {
        let added_len = bytes.len();
        let asset = RamMountedAsset { rel_path: clean.clone(), bytes: Bytes::from(bytes), mime_type, sha256 };
        let prev_len = self.assets.write().insert(clean, asset.clone()).map_or(0, |old| old.bytes.len());
        let net_delta = added_len.saturating_sub(prev_len);
        if net_delta > 0 {
            self.total_bytes.fetch_add(net_delta, Ordering::Relaxed);
            store.account_growth(&self.app_id, net_delta);
        }
        asset
    }

    pub async fn resolve_or_fetch_asset(&self, rel_path: &str, store: &RamFappMountStore) -> Option<RamMountedAsset> {
        if let Some(hit) = self.resolve_local_asset(rel_path) { return Some(hit); }
        if self.try_bulk_upgrade_from_archive(store).await
            && let Some(hit) = self.resolve_local_asset(rel_path)
        {
            return Some(hit);
        }
        let clean = validate_safe_archive_rel_path(rel_path).ok()?;
        let disk_cache = store.disk_cache();
        if let Some(ref cache) = disk_cache
            && let Ok(Some(cached)) = cache
                .get_by_app_version(self.app_id.clone(), self.version.clone(), Some(clean.clone()))
                .await
            && !cached.bytes.is_empty()
            && cached.bytes.len() <= MAX_RAM_STREAM_ASSET_BYTES
        {
            let mime_type = cached.meta.content_type.unwrap_or_else(|| infer_mime_type(&clean).to_string());
            return Some(self.insert_asset(clean, cached.bytes, mime_type, cached.meta.sha256, store));
        }

        let fetcher = self.remote_fetcher.as_ref()?.clone();
        let fetched = (fetcher)(self.app_id.clone(), self.version.clone(), clean.clone()).await.ok()??;
        if fetched.bytes.is_empty() || fetched.bytes.len() > MAX_RAM_STREAM_ASSET_BYTES { return None; }
        let sha256 = fetched.sha256.filter(|s| s.len() == 64).unwrap_or_else(|| sha256_hex(&fetched.bytes));
        let mime_type = fetched.content_type.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| infer_mime_type(&clean).to_string());
        if let Some(ref cache) = disk_cache {
            let key = SceneDiskCacheKey::new(&self.app_id, &self.version, format!("{sha256}:{clean}"));
            cache.put_writeback(key, fetched.bytes.clone(), None, Some(mime_type.clone()), Some(clean.clone()));
        }
        Some(self.insert_asset(clean, fetched.bytes, mime_type, sha256, store))
    }
}

struct StoreInner {
    entries: HashMap<String, Arc<RamMountedApp>>,
    pinned_keys: Vec<String>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

/// Callback invoked immediately after a `.fapp` finishes RAM mounting or disk hydration so
/// [`super::runtime_server::LocalSceneRuntimeServer`] can schedule background AOT HTML pre-prepare.
pub(super) type RamMountWarmupHook = Arc<dyn Fn(Arc<RamMountedApp>) + Send + Sync>;

/// Thread-safe bounded `64 MiB` LRU store holding ephemeral Swipe Feed apps purely in RAM,
/// with pinned active/next-slot protection and optional single-RTT archive + disk cache backing.
pub struct RamFappMountStore {
    inner: Mutex<StoreInner>,
    archive_fetcher: RwLock<Option<RemoteFappArchiveFetcher>>,
    disk_cache: RwLock<Option<SceneDiskCache>>,
    poster_cache: RwLock<Option<Arc<ScenePosterCache>>>,
    feed_sequence: RwLock<Vec<String>>,
    verification_policy: RwLock<FappVerificationPolicy>,
    on_mount_hook: RwLock<Option<RamMountWarmupHook>>,
}

impl Default for RamFappMountStore {
    fn default() -> Self { Self::new(MAX_RAM_FAPP_ENTRIES, MAX_RAM_FAPP_STORE_BYTES) }
}

impl RamFappMountStore {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                entries: HashMap::new(),
                pinned_keys: Vec::new(),
                total_bytes: 0,
                tick: 0,
                max_entries: max_entries.max(1),
                max_bytes: max_bytes.max(64 * 1024),
            }),
            archive_fetcher: RwLock::new(None),
            disk_cache: RwLock::new(None),
            poster_cache: RwLock::new(Some(ScenePosterCache::open_default_lazy())),
            feed_sequence: RwLock::new(Vec::new()),
            verification_policy: RwLock::new(FappVerificationPolicy::default().allow_self_signed_community(true)),
            on_mount_hook: RwLock::new(None),
        }
    }

    fn normalize_key(app_id: &str) -> String { app_id.trim().to_ascii_lowercase() }
    pub fn set_archive_fetcher(&self, fetcher: Option<RemoteFappArchiveFetcher>) { *self.archive_fetcher.write() = fetcher; }
    pub fn archive_fetcher(&self) -> Option<RemoteFappArchiveFetcher> { self.archive_fetcher.read().clone() }
    pub fn set_disk_cache(&self, cache: Option<SceneDiskCache>) { *self.disk_cache.write() = cache; }
    pub fn disk_cache(&self) -> Option<SceneDiskCache> { self.disk_cache.read().clone() }
    pub fn set_poster_cache(&self, cache: Option<Arc<ScenePosterCache>>) { *self.poster_cache.write() = cache; }
    pub fn poster_cache(&self) -> Option<Arc<ScenePosterCache>> { self.poster_cache.read().clone() }
    pub fn set_feed_sequence(&self, app_ids: &[&str]) {
        let mut seq = self.feed_sequence.write();
        seq.clear();
        for id in app_ids {
            let clean = id.trim();
            if !clean.is_empty() && !seq.iter().any(|existing| existing.eq_ignore_ascii_case(clean)) {
                seq.push(clean.to_string());
            }
        }
    }
    pub fn feed_sequence(&self) -> Vec<String> { self.feed_sequence.read().clone() }
    pub fn set_verification_policy(&self, policy: FappVerificationPolicy) { *self.verification_policy.write() = policy; }
    pub fn verification_policy(&self) -> FappVerificationPolicy { self.verification_policy.read().clone() }
    pub(super) fn set_on_mount_hook(&self, hook: Option<RamMountWarmupHook>) { *self.on_mount_hook.write() = hook; }
    pub(super) fn notify_mounted(&self, entry: &Arc<RamMountedApp>) {
        if let Some(hook) = self.on_mount_hook.read().clone() {
            (hook)(Arc::clone(entry));
        }
    }

    /// Protects the active and neighbor-slot mounts (`[N-1, N, N+1, N+2]`) from LRU eviction.
    pub fn set_pinned_apps(&self, app_ids: &[&str]) {
        let mut guard = self.inner.lock();
        guard.pinned_keys.clear();
        for id in app_ids {
            let key = Self::normalize_key(id);
            if !key.is_empty() && !guard.pinned_keys.contains(&key) && guard.pinned_keys.len() < MAX_PINNED_RAM_APPS {
                guard.pinned_keys.push(key);
            }
        }
    }
    pub fn pin_app(&self, app_id: &str) {
        let key = Self::normalize_key(app_id);
        if key.is_empty() { return; }
        let mut guard = self.inner.lock();
        if !guard.pinned_keys.contains(&key) {
            if guard.pinned_keys.len() >= MAX_PINNED_RAM_APPS { guard.pinned_keys.remove(0); }
            guard.pinned_keys.push(key);
        }
    }
    pub fn unpin_app(&self, app_id: &str) {
        let key = Self::normalize_key(app_id);
        self.inner.lock().pinned_keys.retain(|k| k != &key);
    }
    pub fn pinned_apps(&self) -> Vec<String> { self.inner.lock().pinned_keys.clone() }

    pub fn get(&self, app_id: &str) -> Option<Arc<RamMountedApp>> {
        let mut guard = self.inner.lock();
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        let entry = guard.entries.get(&Self::normalize_key(app_id))?.clone();
        entry.last_used_tick.store(tick, Ordering::Relaxed);
        Some(entry)
    }
    pub fn contains(&self, app_id: &str) -> bool { self.inner.lock().entries.contains_key(&Self::normalize_key(app_id)) }
    pub fn mounted_version(&self, app_id: &str) -> Option<String> {
        self.inner.lock().entries.get(&Self::normalize_key(app_id)).map(|e| e.version.clone())
    }
    pub fn asset_count(&self, app_id: &str) -> usize {
        self.inner.lock().entries.get(&Self::normalize_key(app_id)).map_or(0, |e| e.asset_count())
    }
    pub fn total_bytes(&self) -> usize { self.inner.lock().total_bytes }
    pub fn len(&self) -> usize { self.inner.lock().entries.len() }
    pub fn is_empty(&self) -> bool { self.inner.lock().entries.is_empty() }

    fn insert_entry(&self, entry: Arc<RamMountedApp>) {
        let key = Self::normalize_key(&entry.app_id);
        let sz = entry.total_bytes();
        {
            let mut guard = self.inner.lock();
            if let Some(prev) = guard.entries.remove(&key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(prev.total_bytes());
            }
            Self::evict_to_fit(&mut guard, &key, sz, true);
            guard.tick = guard.tick.wrapping_add(1);
            entry.last_used_tick.store(guard.tick, Ordering::Relaxed);
            guard.total_bytes = guard.total_bytes.saturating_add(sz);
            guard.entries.insert(key, Arc::clone(&entry));
        }
        self.seed_poster_from_ram_app(&entry, None);
        self.notify_mounted(&entry);
    }

    pub(super) fn account_growth(&self, keep_app_id: &str, added_bytes: usize) {
        let keep_key = Self::normalize_key(keep_app_id);
        let mut guard = self.inner.lock();
        guard.total_bytes = guard.total_bytes.saturating_add(added_bytes);
        Self::evict_to_fit(&mut guard, &keep_key, 0, false);
    }

    fn evict_to_fit(guard: &mut StoreInner, protected_key: &str, incoming: usize, need_slot: bool) {
        while !guard.entries.is_empty()
            && ((need_slot && guard.entries.len() >= guard.max_entries)
                || guard.total_bytes.saturating_add(incoming) > guard.max_bytes)
        {
            let Some(victim) = guard
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != protected_key && !guard.pinned_keys.iter().any(|p| p == k.as_str()))
                .min_by_key(|(_, e)| e.last_used_tick.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = guard.entries.remove(&victim) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.total_bytes());
            }
        }
        while need_slot && guard.entries.len() >= guard.max_entries {
            let Some(victim) = guard
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != protected_key)
                .min_by_key(|(_, e)| e.last_used_tick.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = guard.entries.remove(&victim) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.total_bytes());
            }
        }
    }

    /// Mounts a directly streamed HTML entrypoint (and optional lazy remote sub-asset fetcher)
    /// into RAM with zero ZIP download, zero client unzip, and zero disk writes.
    pub fn mount_ram_stream_index(&self, spec: RamStreamMountSpec) -> Result<RamMountedAppSummary, String> {
        let clean_id = spec.app_id.trim();
        if !is_valid_app_id(clean_id) { return Err(format!("invalid app_id `{}`", spec.app_id)); }
        let clean_entry = validate_safe_archive_rel_path(&spec.entry_rel_path)
            .map_err(|e| format!("invalid entry_rel_path: {e}"))?;
        if spec.html_bytes.is_empty() || spec.html_bytes.len() > MAX_RAM_STREAM_ASSET_BYTES {
            return Err("streamed HTML entrypoint is empty or exceeds 16 MiB".to_string());
        }
        let html_sha = spec.html_sha256.filter(|s| s.len() == 64).unwrap_or_else(|| sha256_hex(&spec.html_bytes));
        let pkg_sha = if spec.package_sha256.trim().is_empty() { html_sha.clone() } else { spec.package_sha256.trim().to_ascii_lowercase() };
        let total_bytes = spec.html_bytes.len();
        let mut assets = HashMap::with_capacity(4);
        assets.insert(
            clean_entry.clone(),
            RamMountedAsset { rel_path: clean_entry.clone(), bytes: Bytes::from(spec.html_bytes), mime_type: "text/html; charset=utf-8".to_string(), sha256: html_sha },
        );
        let slug = if spec.slug.trim().is_empty() { clean_id.to_string() } else { spec.slug.trim().to_string() };
        let summary = RamMountedAppSummary {
            app_id: clean_id.to_string(),
            version: spec.version.trim().to_string(),
            slug: slug.clone(),
            package_sha256: pkg_sha.clone(),
            entry_rel_path: clean_entry.clone(),
            total_bytes,
        };
        self.insert_entry(Arc::new(RamMountedApp {
            app_id: clean_id.to_string(),
            version: summary.version.clone(),
            slug,
            package_sha256: pkg_sha,
            entry_rel_path: clean_entry,
            manifest: spec.manifest,
            interactive: spec.interactive,
            category: spec.category,
            remote_fetcher: spec.remote_fetcher,
            assets: RwLock::new(assets),
            total_bytes: AtomicUsize::new(total_bytes),
            last_used_tick: AtomicU64::new(0),
            archive_upgrade_attempted: AtomicBool::new(false),
            archive_upgrade_lock: tokio::sync::Mutex::new(()),
        }));
        Ok(summary)
    }

    fn mount_verified_fapp_package(
        &self,
        expected_app_id: Option<&str>,
        verified: VerifiedFappPackage,
    ) -> Result<RamMountedAppSummary, String> {
        if let Some(expected) = expected_app_id.map(str::trim).filter(|s| !s.is_empty())
            && !verified.manifest.id.eq_ignore_ascii_case(expected)
        {
            return Err(format!("package manifest.id `{}` does not match expected `{expected}`", verified.manifest.id));
        }
        let clean_entry = validate_safe_archive_rel_path(
            verified.manifest.entry.web_index.as_deref().unwrap_or("ui/web/index.html"),
        )
        .map_err(|e| format!("invalid manifest web_index: {e}"))?;
        let mut total_bytes = 0usize;
        let mut assets = HashMap::with_capacity(verified.files.len());
        for (rel, bytes) in verified.files {
            total_bytes = total_bytes.saturating_add(bytes.len());
            let sha = verified.file_hashes.get(&rel).cloned().unwrap_or_else(|| sha256_hex(&bytes));
            let mime_type = infer_mime_type(&rel).to_string();
            assets.insert(rel.clone(), RamMountedAsset { rel_path: rel, bytes: Bytes::from(bytes), mime_type, sha256: sha });
        }
        if !assets.contains_key(&clean_entry) {
            return Err(format!("entry `{clean_entry}` missing from `.fapp` archive"));
        }
        let summary = RamMountedAppSummary {
            app_id: verified.manifest.id.clone(),
            version: verified.manifest.version.clone(),
            slug: verified.manifest.slug.clone(),
            package_sha256: verified.package_sha256.clone(),
            entry_rel_path: clean_entry.clone(),
            total_bytes,
        };
        let interactive = verified.manifest.interactive.clone();
        let category = Some(verified.manifest.category.clone());
        self.insert_entry(Arc::new(RamMountedApp {
            app_id: verified.manifest.id.clone(),
            version: verified.manifest.version.clone(),
            slug: verified.manifest.slug.clone(),
            package_sha256: verified.package_sha256,
            entry_rel_path: clean_entry,
            manifest: Some(verified.manifest),
            interactive,
            category,
            remote_fetcher: None,
            assets: RwLock::new(assets),
            total_bytes: AtomicUsize::new(total_bytes),
            last_used_tick: AtomicU64::new(0),
            archive_upgrade_attempted: AtomicBool::new(true),
            archive_upgrade_lock: tokio::sync::Mutex::new(()),
        }));
        Ok(summary)
    }

    /// Verifies a `.fapp` archive (Ed25519 signature + SHA-256 + manifest + zip-slip/zip-bomb)
    /// and unpacks all files directly into RAM.
    pub fn mount_ram_fapp_bytes_with_policy(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        let verified = inspect_and_verify_fapp(raw_fapp_bytes, policy)
            .map_err(|e| format!("ram fapp verification failed: {e}"))?;
        self.mount_verified_fapp_package(expected_app_id, verified)
    }

    /// Non-blocking async variant offloading `.fapp` ZIP verification & unpacking to `spawn_blocking`.
    pub async fn mount_ram_fapp_bytes_async(
        self: &Arc<Self>,
        expected_app_id: Option<String>,
        raw_fapp_bytes: Vec<u8>,
        policy: FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        let store = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            store.mount_ram_fapp_bytes_with_policy(expected_app_id.as_deref(), &raw_fapp_bytes, &policy)
        })
        .await
        .map_err(|e| format!("ram fapp mount join error: {e}"))?
    }

    /// Fast-path async mount for SHA-256-matched persistent disk cache hits that already passed
    /// full verification under the exact same [`FappVerificationPolicy::policy_fingerprint`].
    /// Falls back transparently to full [`inspect_and_verify_fapp`] on any mismatch or error.
    pub async fn mount_trusted_cached_fapp_bytes_async(
        self: &Arc<Self>,
        expected_app_id: Option<String>,
        raw_fapp_bytes: Vec<u8>,
        expected_package_sha256: String,
        fallback_policy: FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        let store = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let verified = match unpack_trusted_cached_fapp(&raw_fapp_bytes, &expected_package_sha256) {
                Ok(pkg) => pkg,
                Err(_) => inspect_and_verify_fapp(&raw_fapp_bytes, &fallback_policy)
                    .map_err(|e| format!("ram fapp verification failed: {e}"))?,
            };
            store.mount_verified_fapp_package(expected_app_id.as_deref(), verified)
        })
        .await
        .map_err(|e| format!("ram fapp trusted mount join error: {e}"))?
    }

    /// Convenience wrapper using default community-compatible verification policy.
    pub fn mount_ram_fapp_bytes(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
    ) -> Result<RamMountedAppSummary, String> {
        let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
        self.mount_ram_fapp_bytes_with_policy(expected_app_id, raw_fapp_bytes, &policy)
    }
}

struct AotInFlightGuard {
    state: Arc<super::runtime_server::RuntimeServerState>,
    claims: Vec<(super::fapp_cache::PreparedHtmlCacheKey, tokio::sync::watch::Sender<bool>)>,
}

impl AotInFlightGuard {
    fn finish_key(&mut self, key: &super::fapp_cache::PreparedHtmlCacheKey) {
        self.state.aot_in_flight.lock().remove(key);
        if let Some(pos) = self.claims.iter().position(|(k, _)| k == key) {
            let (_, tx) = self.claims.swap_remove(pos);
            let _ = tx.send(true);
        }
    }
}

impl Drop for AotInFlightGuard {
    fn drop(&mut self) {
        if !self.claims.is_empty() {
            let mut map = self.state.aot_in_flight.lock();
            for (k, tx) in self.claims.drain(..) {
                map.remove(&k);
                let _ = tx.send(true);
            }
        }
        if self.state.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.state.aot_idle_notify.notify_waiters();
        }
    }
}

fn run_aot_batch_blocking(
    state: &Arc<super::runtime_server::RuntimeServerState>,
    guard: &mut AotInFlightGuard,
    source: super::fapp_serve::HtmlCapabilitySource,
    app_id: String,
    slug: String,
    raw_bytes: Bytes,
    keys: Vec<super::fapp_cache::PreparedHtmlCacheKey>,
) {
    use super::fapp_serve::{build_fapp_head_bridge_script, resolve_html_source_meta, rewrite_fapp_html_root_paths_cow};
    use super::runtime_html::{
        PREPARED_TOKEN_PLACEHOLDER, PreScannedSceneHtml, build_fapp_html_etag, epoch_etag_tag,
        finalize_prepared_html, is_patchable_session_token,
    };
    use super::tour_bridge::SceneHostBridgeConfig;

    let mut missing = Vec::with_capacity(keys.len());
    for key in keys {
        if state.response_cache.get_html(&key).is_some()
            || state.response_cache.get_html_disk_sync(&key, &state.token).is_some()
        {
            guard.finish_key(&key);
            continue;
        }
        missing.push(key);
    }
    if missing.is_empty() {
        return;
    }

    let epoch = state.response_cache.cache_epoch();
    let epoch_tag = epoch_etag_tag(&epoch);
    let want_disk = state.response_cache.has_disk_cache();
    let raw_html = String::from_utf8_lossy(&raw_bytes);
    let (capability, is_playable_game, tour_hint, csp) = resolve_html_source_meta(&source, &raw_html);
    let use_placeholder = want_disk
        && is_patchable_session_token(&state.token)
        && !raw_html.contains(PREPARED_TOKEN_PLACEHOLDER);
    let active_tok = if use_placeholder { PREPARED_TOKEN_PLACEHOLDER } else { state.token.as_str() };

    let app_prefix = format!("/s/{active_tok}/fapp/{app_id}");
    let rpc_url = format!("/s/{active_tok}/fapp-rpc/{app_id}");
    let vendor_url = format!("/s/{active_tok}/vendor/three@0.180.0/three.module.js");
    let events_url = format!("/s/{active_tok}/events");

    let rewritten = rewrite_fapp_html_root_paths_cow(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);
    let scanned = PreScannedSceneHtml::scan(rewritten.as_ref(), &vendor_url, true);

    let mut disk_writes = Vec::with_capacity(missing.len());
    for key in missing {
        #[cfg(test)]
        super::fapp_serve::record_test_html_prepare(&app_id);

        let prepared = scanned.render_variant(
            Some(&head_bridge),
            &SceneHostBridgeConfig {
                scene_slug: &slug,
                events_url: &events_url,
                autoplay_tour: key.autoplay_tour,
                interaction_mode: key.interaction,
                tour_hint: tour_hint.clone(),
                is_playable_game,
                initial_muted: key.muted,
                preload: key.preload,
                dpr_mode: key.dpr,
                capability,
            },
        );
        let etag = build_fapp_html_etag(
            "fapp-html", &key.sha256, &epoch_tag, key.interaction, key.autoplay_tour, key.muted, key.preload, key.dpr,
        );
        let out = finalize_prepared_html(prepared, &state.token, use_placeholder, etag, csp.clone());
        let etag_copy = out.cached.etag.clone();
        // Publish to L1 RAM and wake any waiting HTTP GET BEFORE performing L2 disk fsync!
        state.response_cache.insert_html(key.clone(), out.cached);
        guard.finish_key(&key);
        if let Some(tpl) = out.disk_template {
            disk_writes.push((key, etag_copy, tpl));
        }
    }
    for (key, etag, tpl) in disk_writes {
        state.response_cache.put_html_disk_sync(
            &key, &epoch, &etag, &tpl.csp, &tpl.template_bytes, &tpl.token_offsets,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn schedule_aot_batch(
    state: Arc<super::runtime_server::RuntimeServerState>,
    source: super::fapp_serve::HtmlCapabilitySource,
    slot: &'static str,
    app_id: String,
    slug: String,
    sha256: String,
    raw_bytes: Bytes,
    interaction: SceneInteractionMode,
    autoplay_tour: bool,
) {
    use super::fapp_cache::PreparedHtmlCacheKey;

    if !state.is_aot_preprepare_enabled() { return; }
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return; };
    let dpr = state.active_dpr_mode();
    let active_muted = state.active_muted();
    let candidates = [
        PreparedHtmlCacheKey {
            app_or_slug: app_id.clone(), slot, sha256: sha256.clone(), interaction, autoplay_tour,
            muted: true, preload: true, dpr,
        },
        PreparedHtmlCacheKey {
            app_or_slug: app_id.clone(), slot, sha256, interaction, autoplay_tour,
            muted: active_muted, preload: false, dpr,
        },
    ];
    let mut claimed_keys = Vec::with_capacity(2);
    let mut claims = Vec::with_capacity(2);
    {
        let mut inflight = state.aot_in_flight.lock();
        for key in candidates {
            if state.response_cache.get_html(&key).is_none() && !inflight.contains_key(&key) {
                let (tx, rx) = tokio::sync::watch::channel(false);
                inflight.insert(key.clone(), rx);
                claimed_keys.push(key.clone());
                claims.push((key, tx));
            }
        }
    }
    if claimed_keys.is_empty() { return; }
    state.aot_active_count.fetch_add(1, Ordering::AcqRel);
    let mut guard = AotInFlightGuard { state: Arc::clone(&state), claims };
    handle.spawn(async move {
        tokio::task::yield_now().await;
        let Ok(_permit) = state.aot_semaphore.acquire().await else {
            drop(guard);
            return;
        };
        let state_bg = Arc::clone(&state);
        let _ = tokio::task::spawn_blocking(move || {
            run_aot_batch_blocking(&state_bg, &mut guard, source, app_id, slug, raw_bytes, claimed_keys);
            drop(guard);
        })
        .await;
    });
}

/// Schedules a low-priority background AOT pre-prepare for a RAM-mounted `.fapp` (`preload=1` & `0`).
pub(super) fn schedule_ram_app_aot_preprepare(
    state: Arc<super::runtime_server::RuntimeServerState>,
    ram_app: Arc<RamMountedApp>,
) {
    state.ram_store.seed_poster_from_ram_app(&ram_app, None);
    let Some(asset) = ram_app.entry_asset() else { return; };
    let (interaction, autoplay_tour) = ram_app.resolve_playback(None, None);
    let (app_id, slug) = (ram_app.app_id.clone(), ram_app.slug.clone());
    schedule_aot_batch(
        state,
        super::fapp_serve::HtmlCapabilitySource::Ram(ram_app),
        "ram",
        app_id,
        slug,
        asset.sha256,
        asset.bytes,
        interaction,
        autoplay_tour,
    );
}

#[cfg(test)]
#[path = "ram_stream_tests.rs"]
mod tests;
