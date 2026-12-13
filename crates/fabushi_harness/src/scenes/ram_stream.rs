//! Bounded zero-disk RAM mount store (`64 MiB` LRU) for Swipe Feed `.fapp` streaming playback.
//!
//! Enables Douyin-style instant cloud play with ZERO client disk writes, ZERO `fsync`, and ZERO
//! `~/.fabushi/apps/registry.json` mutation:
//! - Primary path: [`RamFappMountStore::mount_ram_stream_index`] mounts directly streamed HTML
//!   plus an optional lazy remote sub-asset fetcher (`/api/v1/fabushi/apps/stream/{app_id}/{ver}/*`).
//! - Fallback path (older servers): [`RamFappMountStore::mount_ram_fapp_bytes_with_policy`] verifies
//!   Ed25519 + SHA-256 + manifest and unpacks `.fapp` entries straight into RAM (~0.8 ms).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use axum::body::Bytes;
use parking_lot::{Mutex, RwLock};

use crate::apps::infer_mime_type;
use crate::apps::interactive_spec::InteractivePluginSpec;
use crate::apps::manifest::{FabushiAppManifestV1, is_valid_app_id, validate_safe_archive_rel_path};
use crate::apps::package::{FappVerificationPolicy, inspect_and_verify_fapp, sha256_hex};

use super::fapp_serve_helpers::{
    SceneRuntimeCapability, build_fapp_loopback_csp, default_fapp_loopback_csp,
    detect_scene_runtime_capability, detect_scene_runtime_capability_with_interactive,
    resolve_effective_fapp_playback, resolve_effective_playback_from_interactive,
    tour_hint_from_interactive, tour_hint_from_manifest,
};
use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::SceneTourBridgeHint;

/// Hard RAM ceiling for ephemeral Swipe Feed apps (64 MiB).
pub const MAX_RAM_FAPP_STORE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of simultaneously mounted ephemeral feed apps in RAM.
pub const MAX_RAM_FAPP_ENTRIES: usize = 48;
/// Maximum single lazily-streamed sub-asset size (16 MiB).
pub const MAX_RAM_STREAM_ASSET_BYTES: usize = 16 * 1024 * 1024;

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
    assets: RwLock<HashMap<String, RamMountedAsset>>,
    total_bytes: AtomicUsize,
    last_used_tick: AtomicU64,
}

impl RamMountedApp {
    pub fn total_bytes(&self) -> usize { self.total_bytes.load(Ordering::Relaxed) }
    pub fn csp_header(&self) -> String {
        self.manifest.as_ref().map(build_fapp_loopback_csp).unwrap_or_else(|| default_fapp_loopback_csp().to_string())
    }
    pub fn tour_hint(&self) -> Option<SceneTourBridgeHint> {
        match &self.manifest {
            Some(m) => tour_hint_from_manifest(m),
            None => tour_hint_from_interactive(self.interactive.as_ref()),
        }
    }
    pub fn is_playable_game(&self) -> bool {
        self.manifest.as_ref().and_then(|m| m.interactive.as_ref()).or(self.interactive.as_ref()).is_some_and(|i| i.asset_kind.is_game())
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
            && !clean.starts_with(&format!("{parent}/"))
            && let Some(hit) = map.get(&format!("{parent}/{clean}"))
        {
            return Some(hit.clone());
        }
        if !clean.starts_with("ui/web/") && let Some(hit) = map.get(&format!("ui/web/{clean}")) {
            return Some(hit.clone());
        }
        None
    }
    pub async fn resolve_or_fetch_asset(&self, rel_path: &str, store: &RamFappMountStore) -> Option<RamMountedAsset> {
        if let Some(hit) = self.resolve_local_asset(rel_path) { return Some(hit); }
        let fetcher = self.remote_fetcher.as_ref()?.clone();
        let clean = validate_safe_archive_rel_path(rel_path).ok()?;
        let fetched = (fetcher)(self.app_id.clone(), self.version.clone(), clean.clone()).await.ok()??;
        if fetched.bytes.is_empty() || fetched.bytes.len() > MAX_RAM_STREAM_ASSET_BYTES { return None; }
        let sha256 = fetched.sha256.filter(|s| s.len() == 64).unwrap_or_else(|| sha256_hex(&fetched.bytes));
        let mime_type = fetched.content_type.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| infer_mime_type(&clean).to_string());
        let added_len = fetched.bytes.len();
        let asset = RamMountedAsset { rel_path: clean.clone(), bytes: Bytes::from(fetched.bytes), mime_type, sha256 };
        let prev_len = self.assets.write().insert(clean, asset.clone()).map_or(0, |old| old.bytes.len());
        let net_delta = added_len.saturating_sub(prev_len);
        if net_delta > 0 {
            self.total_bytes.fetch_add(net_delta, Ordering::Relaxed);
            store.account_growth(&self.app_id, net_delta);
        }
        Some(asset)
    }
}

struct StoreInner {
    entries: HashMap<String, Arc<RamMountedApp>>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

/// Thread-safe bounded `64 MiB` LRU store holding ephemeral Swipe Feed apps purely in RAM.
pub struct RamFappMountStore { inner: Mutex<StoreInner> }

impl Default for RamFappMountStore {
    fn default() -> Self { Self::new(MAX_RAM_FAPP_ENTRIES, MAX_RAM_FAPP_STORE_BYTES) }
}

impl RamFappMountStore {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self { inner: Mutex::new(StoreInner { entries: HashMap::new(), total_bytes: 0, tick: 0, max_entries: max_entries.max(1), max_bytes: max_bytes.max(64 * 1024) }) }
    }
    fn normalize_key(app_id: &str) -> String { app_id.trim().to_ascii_lowercase() }
    pub fn get(&self, app_id: &str) -> Option<Arc<RamMountedApp>> {
        let mut guard = self.inner.lock();
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        let entry = guard.entries.get(&Self::normalize_key(app_id))?.clone();
        entry.last_used_tick.store(tick, Ordering::Relaxed);
        Some(entry)
    }
    pub fn contains(&self, app_id: &str) -> bool { self.inner.lock().entries.contains_key(&Self::normalize_key(app_id)) }
    pub fn mounted_version(&self, app_id: &str) -> Option<String> { self.inner.lock().entries.get(&Self::normalize_key(app_id)).map(|e| e.version.clone()) }
    pub fn total_bytes(&self) -> usize { self.inner.lock().total_bytes }
    pub fn len(&self) -> usize { self.inner.lock().entries.len() }
    pub fn is_empty(&self) -> bool { self.inner.lock().entries.is_empty() }

    fn insert_entry(&self, entry: Arc<RamMountedApp>) {
        let key = Self::normalize_key(&entry.app_id);
        let sz = entry.total_bytes();
        let mut guard = self.inner.lock();
        if let Some(prev) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.total_bytes());
        }
        Self::evict_to_fit(&mut guard, &key, sz, true);
        guard.tick = guard.tick.wrapping_add(1);
        entry.last_used_tick.store(guard.tick, Ordering::Relaxed);
        guard.total_bytes = guard.total_bytes.saturating_add(sz);
        guard.entries.insert(key, entry);
    }

    fn account_growth(&self, keep_app_id: &str, added_bytes: usize) {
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
        if !is_valid_app_id(clean_id) {
            return Err(format!("invalid app_id `{}`", spec.app_id));
        }
        let clean_entry = validate_safe_archive_rel_path(&spec.entry_rel_path)
            .map_err(|e| format!("invalid entry_rel_path: {e}"))?;
        if spec.html_bytes.is_empty() || spec.html_bytes.len() > MAX_RAM_STREAM_ASSET_BYTES {
            return Err("streamed HTML entrypoint is empty or exceeds 16 MiB".to_string());
        }
        let html_sha = spec.html_sha256.filter(|s| s.len() == 64).unwrap_or_else(|| sha256_hex(&spec.html_bytes));
        let pkg_sha = if spec.package_sha256.trim().is_empty() {
            html_sha.clone()
        } else {
            spec.package_sha256.trim().to_ascii_lowercase()
        };
        let total_bytes = spec.html_bytes.len();
        let mut assets = HashMap::with_capacity(4);
        assets.insert(
            clean_entry.clone(),
            RamMountedAsset {
                rel_path: clean_entry.clone(),
                bytes: Bytes::from(spec.html_bytes),
                mime_type: "text/html; charset=utf-8".to_string(),
                sha256: html_sha,
            },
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
        }));
        Ok(summary)
    }

    /// Verifies a `.fapp` archive (Ed25519 signature + SHA-256 + manifest) and unpacks its files
    /// directly into RAM with ZERO disk writes, ZERO `fsync`, and ZERO `registry.json` mutation.
    pub fn mount_ram_fapp_bytes_with_policy(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        let verified = inspect_and_verify_fapp(raw_fapp_bytes, policy)
            .map_err(|e| format!("ram fapp verification failed: {e}"))?;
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
        }));
        Ok(summary)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::manifest::{AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier};
    use crate::apps::package::{FappPackageBuilder, generate_ed25519_keypair};

    #[tokio::test]
    async fn ram_store_streams_index_lazy_fetches_subassets_and_verifies_fapp_in_ram() {
        let store = RamFappMountStore::new(2, 256 * 1024);
        let fetcher: RemoteStreamAssetFetcher = Arc::new(|_aid, _ver, rel| {
            Box::pin(async move {
                Ok((rel == "app.js" || rel == "ui/web/app.js").then(|| RamStreamedAsset {
                    bytes: b"console.log('streamed-lazy');".to_vec(),
                    content_type: Some("application/javascript; charset=utf-8".to_string()),
                    sha256: None,
                }))
            })
        });
        let s = store
            .mount_ram_stream_index(RamStreamMountSpec {
                app_id: "io.fabushi.stream.demo".into(),
                version: "1.0.0".into(),
                slug: "stream-demo".into(),
                package_sha256: String::new(),
                entry_rel_path: "ui/web/index.html".into(),
                html_bytes: b"<!doctype html><html><body><canvas></canvas></body></html>".to_vec(),
                html_sha256: None,
                manifest: None,
                interactive: None,
                category: Some("entertainment".into()),
                remote_fetcher: Some(fetcher),
            })
            .expect("mount stream index");
        assert_eq!(s.app_id, "io.fabushi.stream.demo");
        let app = store.get("io.fabushi.stream.demo").unwrap();
        let js = app.resolve_or_fetch_asset("app.js", &store).await.unwrap();
        assert_eq!(js.bytes.as_ref(), b"console.log('streamed-lazy');");
        assert!(app.resolve_or_fetch_asset("../secret", &store).await.is_none());

        let (sk, vk) = generate_ed25519_keypair().expect("keypair");
        let policy = FappVerificationPolicy::default().with_trusted_key("ram-k1", vk);
        let mut m = FabushiAppManifestV1::default();
        m.id = "io.fabushi.ram.pinball".into();
        m.slug = "pinball".into();
        m.name = "Pinball".into();
        m.version = "1.0.0".into();
        m.category = "game".into();
        m.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
        m.trust_tier = AppTrustTier::Verified;
        m.platforms = vec![AppPlatform::Desktop];
        m.entry = AppEntrypointsSpec { web_dir: Some("ui/web".into()), web_index: Some("ui/web/index.html".into()), ..Default::default() };
        let mut b = FappPackageBuilder::new(m).unwrap();
        b.add_file("ui/web/index.html", b"<!doctype html><html><body><script>addEventListener('keydown',()=>{});</script></body></html>".to_vec()).unwrap();
        let raw = b.build_signed(&sk, "ram-k1").unwrap();
        let mounted = store.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.ram.pinball"), &raw, &policy).unwrap();
        assert_eq!(mounted.app_id, "io.fabushi.ram.pinball");
        let game = store.get("io.fabushi.ram.pinball").unwrap();
        assert_eq!(game.detect_capability(std::str::from_utf8(&game.entry_asset().unwrap().bytes).unwrap()), SceneRuntimeCapability::KeyboardGame);
        assert!(store.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.ram.other"), &raw, &policy).is_err());
    }
}
