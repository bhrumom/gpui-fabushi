//! Single-RTT multi-file `.fapp` ZIP hydration, persistent disk-cache lookup, bidirectional
//! `[N-1, N, N+1, N+2]` AOT neighbor pre-hydration, and `ScenePosterCache` RAM cover pre-seeding
//! for [`super::ram_stream::RamFappMountStore`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Bytes;

use crate::apps::infer_mime_type;
use crate::apps::installer::InstalledAppStatus;
use crate::apps::interactive_spec::InteractivePluginSpec;
use crate::apps::manifest::{FABUSHI_FAPP_MIME_TYPE, FabushiAppManifestV1, is_valid_app_id};
use crate::apps::package::{
    FappVerificationPolicy, inspect_and_verify_fapp, sha256_hex, verify_bytes_sha256_ct,
};

use super::disk_cache::{SceneDiskCache, SceneDiskCacheKey};
use super::fapp_serve::{resolve_effective_fapp_playback, resolve_fapp_asset_with_fallback};
use super::poster_cache::{MAX_POSTER_ENTRY_BYTES, ScenePosterCache};
use super::ram_stream::{
    RamFappMountStore, RamMountedApp, RamMountedAppSummary, RamMountedAsset, RamStreamMountSpec,
    RemoteStreamAssetFetcher, schedule_aot_batch, schedule_ram_app_aot_preprepare,
};

/// Maximum compressed `.fapp` archive size eligible for single-RTT bulk ZIP RAM mount (16 MiB).
pub const MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
/// Bidirectional AOT pre-hydration neighbor window size (`[N-1, N, N+1, N+2]`).
pub const BIDIRECTIONAL_PREHYDRATE_WINDOW: usize = 4;

/// Computes up to [`BIDIRECTIONAL_PREHYDRATE_WINDOW`] deduplicated feed indices covering
/// bidirectional neighbors `[N-1, N, N+1, N+2]` (ordered by directional urgency
/// `[N, N + dir, N + 2*dir, N - dir]`, wrapping modulo `len`).
pub fn bidirectional_neighbor_indices(len: usize, active_idx: usize, swipe_dir: i8) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    let cur = active_idx.min(len - 1) as isize;
    let n = len as isize;
    let sign: isize = if swipe_dir < 0 { -1 } else { 1 };
    let mut out = Vec::with_capacity(len.min(BIDIRECTIONAL_PREHYDRATE_WINDOW));
    for off in [0isize, sign, sign * 2, -sign] {
        let idx = (((cur + off) % n) + n) as usize % len;
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
    out
}

/// Selects up to [`BIDIRECTIONAL_PREHYDRATE_WINDOW`] items from `items` covering `[N-1, N, N+1, N+2]`.
pub fn select_bidirectional_window<T: Clone>(
    items: &[T],
    active_idx: usize,
    swipe_dir: i8,
) -> Vec<T> {
    bidirectional_neighbor_indices(items.len(), active_idx, swipe_dir)
        .into_iter()
        .filter_map(|idx| items.get(idx).cloned())
        .collect()
}

/// Complete `.fapp` ZIP archive payload returned by a single-RTT package download callback.
#[derive(Debug, Clone)]
pub struct RamFetchedFappArchive {
    pub bytes: Vec<u8>,
    pub sha256: Option<String>,
    pub etag: Option<String>,
}

/// Async fetcher downloading a complete `.fapp` archive in 1 HTTP request for multi-file bulk mount.
pub type RemoteFappArchiveFetcher = Arc<
    dyn Fn(
            String,
            String,
        )
            -> Pin<Box<dyn Future<Output = Result<Option<RamFetchedFappArchive>, String>> + Send>>
        + Send
        + Sync,
>;

/// Request parameters for [`RamFappMountStore::hydrate_remote_fapp`].
pub struct RemoteFappMountRequest {
    pub app_id: String,
    pub version: String,
    pub slug: String,
    pub package_sha256: String,
    pub file_count: Option<usize>,
    pub archive_size_bytes: Option<u64>,
    pub manifest: Option<FabushiAppManifestV1>,
    pub interactive: Option<InteractivePluginSpec>,
    pub category: Option<String>,
    pub verification_policy: FappVerificationPolicy,
    pub archive_fetcher: Option<RemoteFappArchiveFetcher>,
    pub stream_fetcher: Option<RemoteStreamAssetFetcher>,
    pub disk_cache: Option<SceneDiskCache>,
}

/// Returns `true` when fetching the complete `.fapp` ZIP archive in 1 RTT should be preferred
/// over per-asset streaming (multi-file packages `file_count > 1` or compact archives `<= 16 MiB`).
pub fn should_prefer_single_rtt_archive(
    file_count: Option<usize>,
    archive_size_bytes: Option<u64>,
) -> bool {
    if archive_size_bytes.is_some_and(|sz| sz > MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES as u64) {
        return false;
    }
    if file_count.is_some_and(|n| n > 1) {
        return true;
    }
    archive_size_bytes.is_some_and(|sz| sz > 0 && sz <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES as u64)
}

async fn lookup_cached_archive(
    cache: &SceneDiskCache,
    app_id: &str,
    version: &str,
    package_sha256: &str,
) -> Option<(Vec<u8>, Option<String>)> {
    let hit = if !package_sha256.trim().is_empty() {
        cache
            .get(SceneDiskCacheKey::new(app_id, version, package_sha256.trim()))
            .await
            .ok()
            .flatten()
    } else {
        cache
            .get_by_app_version(app_id.to_string(), version.to_string(), None)
            .await
            .ok()
            .flatten()
    };
    hit.filter(|e| !e.bytes.is_empty() && e.bytes.starts_with(b"PK\x03\x04"))
        .map(|e| (e.bytes, e.meta.verified_policy_tag))
}

fn persist_archive_to_disk_background(
    cache: &SceneDiskCache,
    app_id: &str,
    version: &str,
    package_sha256: &str,
    bytes: Vec<u8>,
    etag: Option<String>,
    verified_policy_tag: Option<String>,
) {
    let key = SceneDiskCacheKey::new(app_id, version, package_sha256);
    cache.put_writeback_verified(
        key,
        bytes,
        etag,
        Some(FABUSHI_FAPP_MIME_TYPE.to_string()),
        None,
        verified_policy_tag,
    );
}

pub(super) fn seed_poster_bytes_into_cache(
    cache: &ScenePosterCache,
    app_id: &str,
    version: &str,
    is_game: bool,
    raw_bytes: &[u8],
) -> bool {
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_POSTER_ENTRY_BYTES {
        return false;
    }
    let fapp_key = ScenePosterCache::fapp_poster_key(app_id, version);
    let game_key = is_game.then(|| ScenePosterCache::game_poster_key(app_id));
    let need_fapp = !cache.has_ram(&fapp_key);
    let need_game = game_key.as_ref().is_some_and(|gk| !cache.has_ram(gk));
    if !need_fapp && !need_game {
        return false;
    }
    let shared = Arc::new(raw_bytes.to_vec());
    let mut seeded = false;
    if need_fapp {
        seeded |= cache.seed_ram_shared_if_absent(&fapp_key, &shared);
    }
    if let Some(gk) = game_key
        && need_game
    {
        seeded |= cache.seed_ram_shared_if_absent(&gk, &shared);
    }
    seeded
}

impl RamMountedApp {
    /// Singleflight single-RTT archive upgrade: on the first sub-asset miss of a streamed app,
    /// loads the `.fapp` ZIP from disk cache or in 1 HTTP request, unpacks & verifies all files
    /// in `spawn_blocking`, mounts them all at once, and pre-seeds `ScenePosterCache` RAM LRU.
    pub(super) async fn try_bulk_upgrade_from_archive(&self, store: &RamFappMountStore) -> bool {
        if self.archive_upgrade_attempted.load(Ordering::Acquire) {
            return false;
        }
        let archive_fetcher = store.archive_fetcher();
        let disk_cache = store.disk_cache();
        if archive_fetcher.is_none() && disk_cache.is_none() {
            return false;
        }
        let _guard = self.archive_upgrade_lock.lock().await;
        if self.archive_upgrade_attempted.load(Ordering::Acquire) {
            return true;
        }
        struct MarkAttemptedOnDrop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for MarkAttemptedOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _mark_on_exit = MarkAttemptedOnDrop(&self.archive_upgrade_attempted);

        let mut from_disk = false;
        let mut fetched_etag: Option<String> = None;
        let raw_from_disk = match &disk_cache {
            Some(cache) => lookup_cached_archive(cache, &self.app_id, &self.version, &self.package_sha256)
                .await
                .filter(|(b, _)| b.len() <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES)
                .map(|(b, _)| b),
            None => None,
        };
        let raw_bytes = match raw_from_disk {
            Some(bytes) => {
                from_disk = true;
                bytes
            }
            None => {
                let Some(fetcher) = archive_fetcher else {
                    return false;
                };
                match (fetcher)(self.app_id.clone(), self.version.clone()).await {
                    Ok(Some(archive))
                        if !archive.bytes.is_empty()
                            && archive.bytes.len() <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES =>
                    {
                        if let Some(ref expected) = archive.sha256
                            && !verify_bytes_sha256_ct(&archive.bytes, expected)
                        {
                            return false;
                        }
                        fetched_etag = archive.etag;
                        archive.bytes
                    }
                    _ => return false,
                }
            }
        };

        let expected_app_id = self.app_id.clone();
        let policy = store.verification_policy();
        let policy_tag = policy.policy_fingerprint();
        let bytes_for_cache = (!from_disk && disk_cache.is_some()).then(|| raw_bytes.clone());
        let unpacked = tokio::task::spawn_blocking(move || {
            let verified = inspect_and_verify_fapp(&raw_bytes, &policy)
                .map_err(|e| format!("ram archive upgrade failed: {e}"))?;
            if !verified.manifest.id.eq_ignore_ascii_case(&expected_app_id) {
                return Err("archive manifest id mismatch".to_string());
            }
            let cover_rel = verified
                .manifest
                .interactive
                .as_ref()
                .and_then(|i| i.cover_asset.clone())
                .or_else(|| verified.manifest.icon.clone());
            let mut extracted = Vec::with_capacity(verified.files.len());
            for (rel, bytes) in verified.files {
                let sha = verified
                    .file_hashes
                    .get(&rel)
                    .cloned()
                    .unwrap_or_else(|| sha256_hex(&bytes));
                let mime_type = infer_mime_type(&rel).to_string();
                extracted.push((
                    rel.clone(),
                    RamMountedAsset {
                        rel_path: rel,
                        bytes: Bytes::from(bytes),
                        mime_type,
                        sha256: sha,
                    },
                ));
            }
            Ok::<(String, Option<String>, Vec<(String, RamMountedAsset)>), String>((
                verified.package_sha256,
                cover_rel,
                extracted,
            ))
        })
        .await;

        let Ok(Ok((pkg_sha, cover_rel, extracted))) = unpacked else {
            return false;
        };

        let mut net_delta = 0usize;
        {
            let mut map = self.assets.write();
            for (rel, asset) in extracted {
                let added_len = asset.bytes.len();
                let prev_len = map.insert(rel, asset).map_or(0, |old| old.bytes.len());
                net_delta = net_delta.saturating_add(added_len.saturating_sub(prev_len));
            }
        }
        if net_delta > 0 {
            self.total_bytes.fetch_add(net_delta, Ordering::Relaxed);
            store.account_growth(&self.app_id, net_delta);
        }
        store.seed_poster_from_ram_app(self, cover_rel.as_deref());
        if let (Some(cache), Some(archive_bytes)) = (&disk_cache, bytes_for_cache) {
            persist_archive_to_disk_background(
                cache,
                &self.app_id,
                &self.version,
                &pkg_sha,
                archive_bytes,
                fetched_etag,
                Some(policy_tag),
            );
        }
        true
    }
}

impl RamFappMountStore {
    /// Pre-seeds `ScenePosterCache` RAM LRU from `app`'s embedded `.fapp` cover asset
    /// (`manifest.interactive.coverAsset` / `manifest.icon`) when no captured poster exists yet.
    pub(super) fn seed_poster_from_ram_app(
        &self,
        app: &RamMountedApp,
        fallback_cover_rel: Option<&str>,
    ) -> bool {
        let Some(cache) = self.poster_cache() else {
            return false;
        };
        let Some(rel) = app
            .cover_rel_path()
            .or_else(|| fallback_cover_rel.map(str::trim).filter(|s| !s.is_empty()))
        else {
            return false;
        };
        let Some(asset) = app.resolve_local_asset(rel) else {
            return false;
        };
        seed_poster_bytes_into_cache(
            &cache,
            &app.app_id,
            &app.version,
            app.is_playable_game(),
            &asset.bytes,
        )
    }

    /// Resolves the `[N-1, N, N+1, N+2]` bidirectional neighbor app IDs around `active_app_id`
    /// from the registered feed sequence.
    pub fn bidirectional_neighbor_app_ids(&self, active_app_id: &str, swipe_dir: i8) -> Vec<String> {
        let seq = self.feed_sequence();
        let needle = active_app_id.trim();
        let Some(active_idx) = seq.iter().position(|id| id.eq_ignore_ascii_case(needle)) else {
            return Vec::new();
        };
        select_bidirectional_window(&seq, active_idx, swipe_dir)
    }

    async fn try_fetch_and_mount_archive(
        self: &Arc<Self>,
        app_id: &str,
        version: &str,
        expected_pkg_sha: &str,
        enforce_single_rtt_cap: bool,
        fetcher: &RemoteFappArchiveFetcher,
        policy: FappVerificationPolicy,
        disk_cache: Option<&SceneDiskCache>,
    ) -> Result<Option<RamMountedAppSummary>, String> {
        let Ok(Some(archive)) = (fetcher)(app_id.to_string(), version.to_string()).await else {
            return Ok(None);
        };
        if archive.bytes.is_empty()
            || (enforce_single_rtt_cap && archive.bytes.len() > MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES)
        {
            return Ok(None);
        }
        let expected_ok = expected_pkg_sha.trim().is_empty()
            || verify_bytes_sha256_ct(&archive.bytes, expected_pkg_sha.trim());
        let hdr_ok = archive
            .sha256
            .as_deref()
            .is_none_or(|s| verify_bytes_sha256_ct(&archive.bytes, s));
        if !expected_ok || !hdr_ok {
            return Ok(None);
        }
        let bytes_for_cache = disk_cache.is_some().then(|| archive.bytes.clone());
        let policy_tag = policy.policy_fingerprint();
        let summary = self
            .mount_ram_fapp_bytes_async(Some(app_id.to_string()), archive.bytes, policy)
            .await?;
        if let (Some(cache), Some(archive_bytes)) = (disk_cache, bytes_for_cache) {
            persist_archive_to_disk_background(
                cache,
                &summary.app_id,
                &summary.version,
                &summary.package_sha256,
                archive_bytes,
                archive.etag,
                Some(policy_tag),
            );
        }
        Ok(Some(summary))
    }

    /// Background opportunistic hydrator for an unmounted neighbor `app_id` using `SceneDiskCache`
    /// or `RemoteFappArchiveFetcher` (invoked during `[N-1, N, N+1, N+2]` AOT pre-hydration).
    pub(super) async fn try_background_hydrate_by_id(self: &Arc<Self>, app_id: &str) -> bool {
        let clean_id = app_id.trim();
        if !is_valid_app_id(clean_id) {
            return false;
        }
        if let Some(existing) = self.get(clean_id) {
            self.seed_poster_from_ram_app(&existing, None);
            return true;
        }
        let policy = self.verification_policy();
        let disk_cache = self.disk_cache();
        if let Some(ref cache) = disk_cache
            && let Some((cached_bytes, _)) = lookup_cached_archive(cache, clean_id, "", "").await
            && self
                .mount_ram_fapp_bytes_async(Some(clean_id.to_string()), cached_bytes, policy.clone())
                .await
                .is_ok()
        {
            return true;
        }
        if let Some(ref fetcher) = self.archive_fetcher()
            && let Ok(Some(_)) = self
                .try_fetch_and_mount_archive(
                    clean_id,
                    "",
                    "",
                    true,
                    fetcher,
                    policy,
                    disk_cache.as_ref(),
                )
                .await
        {
            return true;
        }
        false
    }

    /// Hydrates a remote `.fapp` into RAM using the fastest available path and pre-seeds
    /// `ScenePosterCache` RAM LRU with embedded `manifest.interactive.coverAsset` bytes:
    /// 1. Existing matching RAM mount (`0 ms`).
    /// 2. Persistent bounded disk cache hit (`< 2 ms`, zero network RTTs).
    /// 3. Single-RTT `.fapp` ZIP download + `spawn_blocking` unpack for multi-file (`file_count > 1`)
    ///    or compact (`<= 16 MiB`) packages — mounting every file at once!
    /// 4. Graceful fallback to single-entry streaming (`/apps/stream/...`) if archive fetch is unavailable.
    pub async fn hydrate_remote_fapp(
        self: &Arc<Self>,
        req: RemoteFappMountRequest,
    ) -> Result<RamMountedAppSummary, String> {
        let clean_id = req.app_id.trim().to_string();
        let clean_ver = req.version.trim().to_string();
        if !is_valid_app_id(&clean_id) {
            return Err(format!("invalid app_id `{}`", req.app_id));
        }
        if let Some(existing) = self.get(&clean_id) {
            let ver_ok = clean_ver.is_empty() || existing.version == clean_ver;
            let sha_ok = req.package_sha256.trim().is_empty()
                || existing
                    .package_sha256
                    .eq_ignore_ascii_case(req.package_sha256.trim());
            if ver_ok && sha_ok {
                self.seed_poster_from_ram_app(&existing, None);
                self.notify_mounted(&existing);
                return Ok(existing.summary());
            }
        }

        let disk_cache = req.disk_cache.or_else(|| self.disk_cache());
        let archive_fetcher = req.archive_fetcher.or_else(|| self.archive_fetcher());

        if let Some(ref cache) = disk_cache
            && let Some((cached_bytes, verified_tag)) =
                lookup_cached_archive(cache, &clean_id, &clean_ver, &req.package_sha256).await
        {
            let expected_sha = req.package_sha256.trim();
            let trusted_fast = expected_sha.len() == 64
                && verified_tag.as_deref() == Some(req.verification_policy.policy_fingerprint().as_str());
            let mounted = if trusted_fast {
                self.mount_trusted_cached_fapp_bytes_async(Some(clean_id.clone()), cached_bytes, expected_sha.to_string(), req.verification_policy.clone()).await
            } else {
                self.mount_ram_fapp_bytes_async(Some(clean_id.clone()), cached_bytes, req.verification_policy.clone()).await
            };
            if let Ok(summary) = mounted {
                return Ok(summary);
            }
        }

        let prefer_archive =
            should_prefer_single_rtt_archive(req.file_count, req.archive_size_bytes);
        let mut archive_tried = false;
        let mut last_archive_err: Option<String> = None;
        if prefer_archive && let Some(ref fetcher) = archive_fetcher {
            archive_tried = true;
            match self
                .try_fetch_and_mount_archive(
                    &clean_id,
                    &clean_ver,
                    &req.package_sha256,
                    true,
                    fetcher,
                    req.verification_policy.clone(),
                    disk_cache.as_ref(),
                )
                .await
            {
                Ok(Some(summary)) => return Ok(summary),
                Ok(None) => {}
                Err(err) => last_archive_err = Some(err),
            }
        }

        if let Some(stream_fetcher) = req.stream_fetcher
            && let Ok(Some(index_asset)) =
                (stream_fetcher)(clean_id.clone(), clean_ver.clone(), String::new()).await
        {
            let entry_rel = req
                .manifest
                .as_ref()
                .and_then(|m| m.entry.web_index.clone())
                .unwrap_or_else(|| "ui/web/index.html".to_string());
            let summary = self.mount_ram_stream_index(RamStreamMountSpec {
                app_id: clean_id,
                version: clean_ver,
                slug: req.slug,
                package_sha256: req.package_sha256,
                entry_rel_path: entry_rel,
                html_bytes: index_asset.bytes,
                html_sha256: index_asset.sha256,
                manifest: req.manifest,
                interactive: req.interactive,
                category: req.category,
                remote_fetcher: Some(stream_fetcher),
            })?;
            if let Some(mounted) = self.get(&summary.app_id)
                && let Some(cover_rel) = mounted.cover_rel_path().map(str::to_string)
                && self.poster_cache().is_some_and(|c| {
                    !c.has_ram(&ScenePosterCache::fapp_poster_key(
                        &mounted.app_id,
                        &mounted.version,
                    ))
                })
                && mounted.resolve_or_fetch_asset(&cover_rel, self).await.is_some()
            {
                self.seed_poster_from_ram_app(&mounted, None);
            }
            return Ok(summary);
        }

        if !archive_tried && let Some(ref fetcher) = archive_fetcher {
            match self
                .try_fetch_and_mount_archive(
                    &clean_id,
                    &clean_ver,
                    &req.package_sha256,
                    false,
                    fetcher,
                    req.verification_policy,
                    disk_cache.as_ref(),
                )
                .await
            {
                Ok(Some(summary)) => return Ok(summary),
                Ok(None) => {}
                Err(err) => last_archive_err = Some(err),
            }
        }

        match last_archive_err {
            Some(err) => Err(format!(
                "failed hydrating remote `.fapp` `{clean_id}@{clean_ver}` via archive and stream paths (archive error: {err})"
            )),
            None => Err(format!(
                "failed hydrating remote `.fapp` `{clean_id}@{clean_ver}` via archive and stream paths"
            )),
        }
    }

    /// Hydrates and pins the 4-slot bidirectional neighbor window `[N-1, N, N+1, N+2]`
    /// (ordered `[N, N + dir, N + 2*dir, N - dir]`) into RAM, pre-seeding `ScenePosterCache`
    /// RAM LRU with embedded `.fapp` cover assets and triggering background AOT HTML pre-prepare.
    pub async fn hydrate_bidirectional_window(
        self: &Arc<Self>,
        feed_requests: Vec<RemoteFappMountRequest>,
        active_idx: usize,
        swipe_dir: i8,
    ) -> Vec<Result<RamMountedAppSummary, String>> {
        if feed_requests.is_empty() {
            return Vec::new();
        }
        let seq_ids: Vec<String> = feed_requests.iter().map(|r| r.app_id.clone()).collect();
        let seq_refs: Vec<&str> = seq_ids.iter().map(String::as_str).collect();
        self.set_feed_sequence(&seq_refs);

        let indices = bidirectional_neighbor_indices(feed_requests.len(), active_idx, swipe_dir);
        let pinned_ids: Vec<String> = indices
            .iter()
            .filter_map(|&i| feed_requests.get(i).map(|r| r.app_id.clone()))
            .collect();
        let pinned_refs: Vec<&str> = pinned_ids.iter().map(String::as_str).collect();
        self.set_pinned_apps(&pinned_refs);

        let mut indexed: Vec<Option<RemoteFappMountRequest>> =
            feed_requests.into_iter().map(Some).collect();
        let mut results = Vec::with_capacity(indices.len());
        for idx in indices {
            if let Some(req) = indexed.get_mut(idx).and_then(Option::take) {
                results.push(self.hydrate_remote_fapp(req).await);
            }
        }
        results
    }
}

/// Resolves `[N-1, N, N+1, N+2]` around `active_app_id` (from `ram_store.feed_sequence()` or
/// installed `.fapp` catalog) and schedules background AOT pre-hydration + cover poster seeding.
pub(super) fn resolve_and_prewarm_bidirectional_window(
    state: &Arc<super::runtime_server::RuntimeServerState>,
    active_app_id: &str,
    swipe_dir: i8,
    include_active_aot: bool,
) -> Vec<String> {
    let mut window = state
        .ram_store
        .bidirectional_neighbor_app_ids(active_app_id, swipe_dir);
    let from_feed_seq = !window.is_empty();
    if window.is_empty()
        && let Some(inst) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer))
    {
        let installed_ids: Vec<String> = inst
            .list_installed()
            .into_iter()
            .filter(|r| r.status == InstalledAppStatus::Active)
            .map(|r| r.app_id)
            .collect();
        if let Some(idx) = installed_ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(active_app_id.trim()))
        {
            window = select_bidirectional_window(&installed_ids, idx, swipe_dir);
        }
    }
    if window.is_empty() {
        let trimmed = active_app_id.trim();
        if !trimmed.is_empty() {
            window.push(trimmed.to_string());
        }
    }
    if from_feed_seq {
        let refs: Vec<&str> = window.iter().map(String::as_str).collect();
        state.ram_store.set_pinned_apps(&refs);
    }
    for id in &window {
        if include_active_aot || !id.eq_ignore_ascii_case(active_app_id.trim()) {
            schedule_fapp_aot_preprepare(Arc::clone(state), id);
        }
    }
    window
}

/// Schedules a low-priority background AOT pre-prepare + `ScenePosterCache` cover pre-seed for a
/// RAM-mounted, installed, or disk/archive-hydratable `.fapp`.
pub(super) fn schedule_fapp_aot_preprepare(
    state: Arc<super::runtime_server::RuntimeServerState>,
    app_id: &str,
) {
    if !state.is_aot_preprepare_enabled() {
        return;
    }
    if let Some(ram_app) = state.ram_store.get(app_id) {
        schedule_ram_app_aot_preprepare(state, ram_app);
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let installer = state
        .fapp_host
        .read()
        .as_ref()
        .map(|h| Arc::clone(&h.installer));
    if let Some(inst) = installer
        && let Some(rec) = inst.get_installed_arc(app_id)
    {
        let web_index = rec
            .manifest
            .entry
            .web_index
            .as_deref()
            .unwrap_or("ui/web/index.html")
            .to_string();
        let cover_rel = rec
            .manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref())
            .or(rec.manifest.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let poster_cache = state.ram_store.poster_cache();
        let rec_bg = Arc::clone(&rec);
        let state_track = Arc::clone(&state);
        state.aot_active_count.fetch_add(1, Ordering::AcqRel);
        handle.spawn(async move {
            struct ActiveGuard(Arc<super::runtime_server::RuntimeServerState>);
            impl Drop for ActiveGuard {
                fn drop(&mut self) {
                    if self.0.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
                        self.0.aot_idle_notify.notify_waiters();
                    }
                }
            }
            let _active = ActiveGuard(state_track);
            let Ok(Ok(asset)) = tokio::task::spawn_blocking(move || {
                if let (Some(pc), Some(rel)) = (poster_cache, cover_rel) {
                    let is_game = rec_bg.manifest.category.eq_ignore_ascii_case("game")
                        || rec_bg
                            .manifest
                            .interactive
                            .as_ref()
                            .is_some_and(|i| i.asset_kind.is_game());
                    let fapp_key =
                        ScenePosterCache::fapp_poster_key(&rec_bg.app_id, &rec_bg.manifest.version);
                    if !pc.has_ram(&fapp_key)
                        && let Ok(cover_asset) =
                            resolve_fapp_asset_with_fallback(&inst, &rec_bg, &rel)
                    {
                        seed_poster_bytes_into_cache(
                            &pc,
                            &rec_bg.app_id,
                            &rec_bg.manifest.version,
                            is_game,
                            &cover_asset.to_shared_bytes(),
                        );
                    }
                }
                inst.resolve_verified_asset_arc(&rec_bg.app_id, &web_index)
            })
            .await
            else {
                return;
            };
            let (interaction, autoplay_tour) =
                resolve_effective_fapp_playback(&rec.manifest, None, None);
            schedule_aot_batch(
                state,
                super::fapp_serve::HtmlCapabilitySource::Installed(Arc::clone(&rec)),
                rec.active_slot.dir_name(),
                rec.app_id.clone(),
                rec.manifest.slug.clone(),
                asset.sha256.clone(),
                asset.to_shared_bytes(),
                interaction,
                autoplay_tour,
            );
        });
        return;
    }

    if state.ram_store.disk_cache().is_some() || state.ram_store.archive_fetcher().is_some() {
        let aid = app_id.trim().to_string();
        if aid.is_empty() {
            return;
        }
        state.aot_active_count.fetch_add(1, Ordering::AcqRel);
        handle.spawn(async move {
            struct HydrateActiveGuard(Arc<super::runtime_server::RuntimeServerState>);
            impl Drop for HydrateActiveGuard {
                fn drop(&mut self) {
                    if self.0.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
                        self.0.aot_idle_notify.notify_waiters();
                    }
                }
            }
            let _guard = HydrateActiveGuard(Arc::clone(&state));
            let _ = state.ram_store.try_background_hydrate_by_id(&aid).await;
        });
    }
}
