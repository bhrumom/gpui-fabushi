//! Single-RTT multi-file `.fapp` ZIP hydration, persistent disk-cache lookup, bidirectional
//! `[N-1, N, N+1, N+2]` AOT neighbor pre-hydration, and `ScenePosterCache` RAM cover pre-seeding
//! for [`super::ram_stream::RamFappMountStore`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Bytes;

use crate::apps::infer_mime_type;
use crate::apps::interactive_spec::InteractivePluginSpec;
use crate::apps::manifest::{FABUSHI_FAPP_MIME_TYPE, FabushiAppManifestV1, is_valid_app_id};
use crate::apps::package::{
    FappVerificationPolicy, PreHashedFappBytes, inspect_and_verify_fapp_prehashed, sha256_hex,
};

use super::disk_cache::{SceneDiskCache, SceneDiskCacheKey};
use super::poster_cache::{MAX_POSTER_ENTRY_BYTES, ScenePosterCache};
use super::ram_stream::{
    RamFappMountStore, RamMountedApp, RamMountedAppSummary, RamMountedAsset, RamStreamMountSpec,
    RemoteStreamAssetFetcher,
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

/// Race-free async archive fetcher receiving `(app_id, version, expected_sha256)` per call so
/// concurrent hydrations/prefetches never overwrite a shared global expected-SHA closure.
pub type RemoteFappArchiveFetcherWithSha = Arc<
    dyn Fn(
            String,
            String,
            Option<String>,
        )
            -> Pin<Box<dyn Future<Output = Result<Option<RamFetchedFappArchive>, String>> + Send>>
        + Send
        + Sync,
>;

/// Per-app remote metadata hint (`version`, `expected_sha256`) registered once for background
/// neighbor pre-hydration without racing on global fetcher state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFappAppHint {
    pub version: String,
    pub expected_sha256: Option<String>,
}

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
) -> Option<(PreHashedFappBytes, Option<String>)> {
    let clean_sha = package_sha256.trim();
    let clean_ver = version.trim();
    let hit = if !clean_sha.is_empty() && !clean_ver.is_empty() {
        cache
            .get(SceneDiskCacheKey::new(app_id, clean_ver, clean_sha))
            .await
            .ok()
            .flatten()
    } else if !clean_ver.is_empty() {
        cache
            .get_by_app_version(app_id.to_string(), clean_ver.to_string(), None)
            .await
            .ok()
            .flatten()
    } else {
        cache
            .get_latest_by_app_id(app_id.to_string(), None)
            .await
            .ok()
            .flatten()
    };
    hit.filter(|e| !e.bytes.is_empty() && e.bytes.starts_with(b"PK\x03\x04"))
        .map(|e| {
            let prehashed =
                PreHashedFappBytes::from_verified_shared(Arc::new(e.bytes), e.meta.sha256);
            (prehashed, e.meta.verified_policy_tag)
        })
}

fn persist_archive_to_disk_background_prehashed(
    cache: &SceneDiskCache,
    app_id: &str,
    version: &str,
    archive: &PreHashedFappBytes,
    etag: Option<String>,
    verified_policy_tag: Option<String>,
) {
    let key = SceneDiskCacheKey::new(app_id, version, archive.sha256());
    cache.put_writeback_prehashed(
        key,
        archive,
        etag,
        Some(FABUSHI_FAPP_MIME_TYPE.to_string()),
        None,
        verified_policy_tag,
    );
}

enum ResolvedArchiveFetcher {
    Legacy(RemoteFappArchiveFetcher),
    WithSha(RemoteFappArchiveFetcherWithSha),
}

impl ResolvedArchiveFetcher {
    async fn fetch(
        &self,
        app_id: String,
        version: String,
        expected_sha: Option<String>,
    ) -> Result<Option<RamFetchedFappArchive>, String> {
        match self {
            Self::Legacy(f) => (f)(app_id, version).await,
            Self::WithSha(f) => (f)(app_id, version, expected_sha).await,
        }
    }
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
        let fetcher = store.resolve_archive_fetcher(None);
        let disk_cache = store.disk_cache();
        if fetcher.is_none() && disk_cache.is_none() {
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

        let hint = store.remote_app_hint(&self.app_id);
        let eff_ver = if !self.version.trim().is_empty() {
            self.version.clone()
        } else {
            hint.as_ref().map(|h| h.version.clone()).unwrap_or_default()
        };
        let entry_sha = self.entry_asset().map(|a| a.sha256);
        let self_pkg_sha = (!self.package_sha256.trim().is_empty()
            && entry_sha.as_deref() != Some(self.package_sha256.trim()))
        .then(|| self.package_sha256.trim().to_ascii_lowercase());
        let eff_expected_sha = self_pkg_sha.or_else(|| hint.and_then(|h| h.expected_sha256));

        let mut from_disk = false;
        let mut fetched_etag: Option<String> = None;
        let prehashed_from_disk = match &disk_cache {
            Some(cache) => lookup_cached_archive(
                cache,
                &self.app_id,
                &eff_ver,
                eff_expected_sha.as_deref().unwrap_or(""),
            )
            .await
            .filter(|(p, _)| p.bytes().len() <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES)
            .filter(|(p, _)| {
                eff_expected_sha
                    .as_deref()
                    .is_none_or(|exp| p.matches_sha256_ct(exp))
            })
            .map(|(p, _)| p),
            None => None,
        };
        let prehashed = match prehashed_from_disk {
            Some(p) => {
                from_disk = true;
                p
            }
            None => {
                let Some(ref f) = fetcher else {
                    return false;
                };
                match f
                    .fetch(self.app_id.clone(), eff_ver.clone(), eff_expected_sha.clone())
                    .await
                {
                    Ok(Some(archive))
                        if !archive.bytes.is_empty()
                            && archive.bytes.len() <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES =>
                    {
                        let p = PreHashedFappBytes::from_vec(archive.bytes);
                        if let Some(ref expected) = archive.sha256
                            && !p.matches_sha256_ct(expected)
                        {
                            return false;
                        }
                        if let Some(ref expected) = eff_expected_sha
                            && !p.matches_sha256_ct(expected)
                        {
                            return false;
                        }
                        fetched_etag = archive.etag;
                        p
                    }
                    _ => return false,
                }
            }
        };

        let expected_app_id = self.app_id.clone();
        let policy = store.verification_policy();
        let policy_tag = policy.policy_fingerprint();
        let prehashed_bg = prehashed.clone();
        let unpacked = tokio::task::spawn_blocking(move || {
            let verified = inspect_and_verify_fapp_prehashed(&prehashed_bg, &policy)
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
                verified.manifest.version,
                cover_rel,
                extracted,
            ))
        })
        .await;

        let Ok(Ok((manifest_ver, cover_rel, extracted))) = unpacked else {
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
        self.archive_complete.store(true, Ordering::Release);
        if net_delta > 0 {
            self.total_bytes.fetch_add(net_delta, Ordering::Relaxed);
            store.account_growth(&self.app_id, net_delta);
        }
        store.seed_poster_from_ram_app(self, cover_rel.as_deref());
        if !from_disk
            && let Some(ref cache) = disk_cache
        {
            let persist_ver = if !eff_ver.is_empty() {
                eff_ver.as_str()
            } else {
                manifest_ver.as_str()
            };
            persist_archive_to_disk_background_prehashed(
                cache,
                &self.app_id,
                persist_ver,
                &prehashed,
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

    fn resolve_archive_fetcher(
        &self,
        req_fetcher: Option<RemoteFappArchiveFetcher>,
    ) -> Option<ResolvedArchiveFetcher> {
        if let Some(f) = req_fetcher {
            return Some(ResolvedArchiveFetcher::Legacy(f));
        }
        if let Some(f) = self.archive_fetcher_with_sha() {
            return Some(ResolvedArchiveFetcher::WithSha(f));
        }
        self.archive_fetcher().map(ResolvedArchiveFetcher::Legacy)
    }

    #[allow(clippy::too_many_arguments)]
    async fn try_fetch_and_mount_archive(
        self: &Arc<Self>,
        app_id: &str,
        version: &str,
        expected_pkg_sha: &str,
        enforce_single_rtt_cap: bool,
        fetcher: &ResolvedArchiveFetcher,
        policy: FappVerificationPolicy,
        disk_cache: Option<&SceneDiskCache>,
    ) -> Result<Option<RamMountedAppSummary>, String> {
        let clean_expected = expected_pkg_sha.trim();
        let expected_opt = (!clean_expected.is_empty()).then(|| clean_expected.to_ascii_lowercase());
        let Ok(Some(archive)) = fetcher
            .fetch(app_id.to_string(), version.to_string(), expected_opt)
            .await
        else {
            return Ok(None);
        };
        if archive.bytes.is_empty()
            || (enforce_single_rtt_cap && archive.bytes.len() > MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES)
        {
            return Ok(None);
        }
        // Single-pass SHA-256 verification: compute ONCE and reuse for expected_sha, header sha,
        // inspect_and_verify_fapp_prehashed, and background disk writeback!
        let prehashed = PreHashedFappBytes::from_vec(archive.bytes);
        let expected_ok = clean_expected.is_empty() || prehashed.matches_sha256_ct(clean_expected);
        let hdr_ok = archive
            .sha256
            .as_deref()
            .is_none_or(|s| prehashed.matches_sha256_ct(s));
        if !expected_ok || !hdr_ok {
            return Ok(None);
        }
        let policy_tag = policy.policy_fingerprint();
        let summary = self
            .mount_ram_fapp_prehashed_async(Some(app_id.to_string()), prehashed.clone(), policy)
            .await?;
        if let Some(cache) = disk_cache {
            persist_archive_to_disk_background_prehashed(
                cache,
                &summary.app_id,
                &summary.version,
                &prehashed,
                archive.etag,
                Some(policy_tag),
            );
        }
        Ok(Some(summary))
    }

    /// Background opportunistic hydrator for an unmounted neighbor `app_id` using `SceneDiskCache`
    /// or the race-free `RemoteFappArchiveFetcherWithSha` / `RemoteFappArchiveFetcher` (invoked
    /// during `[N-1, N, N+1, N+2]` AOT pre-hydration).
    pub(super) async fn try_background_hydrate_by_id(self: &Arc<Self>, app_id: &str) -> bool {
        let clean_id = app_id.trim();
        if !is_valid_app_id(clean_id) {
            return false;
        }
        if let Some(existing) = self.get(clean_id) {
            self.seed_poster_from_ram_app(&existing, None);
            if existing.is_archive_complete() {
                return true;
            }
        }
        let policy = self.verification_policy();
        let policy_fp = policy.policy_fingerprint();
        let disk_cache = self.disk_cache();
        let hint = self.remote_app_hint(clean_id);
        let hint_ver = hint.as_ref().map(|h| h.version.as_str()).unwrap_or("");
        let hint_sha = hint
            .as_ref()
            .and_then(|h| h.expected_sha256.as_deref())
            .unwrap_or("");
        if let Some(ref cache) = disk_cache
            && let Some((prehashed, verified_tag)) =
                lookup_cached_archive(cache, clean_id, hint_ver, hint_sha).await
        {
            let sha_ok = hint_sha.is_empty() || prehashed.matches_sha256_ct(hint_sha);
            if sha_ok {
                let trusted_fast = verified_tag.as_deref() == Some(policy_fp.as_str());
                let mounted = if trusted_fast {
                    self.mount_trusted_cached_fapp_preverified_async(
                        Some(clean_id.to_string()),
                        prehashed,
                        policy.clone(),
                    )
                    .await
                } else {
                    self.mount_ram_fapp_prehashed_async(
                        Some(clean_id.to_string()),
                        prehashed,
                        policy.clone(),
                    )
                    .await
                };
                if mounted.is_ok() {
                    return true;
                }
            }
        }
        if let Some(ref fetcher) = self.resolve_archive_fetcher(None)
            && let Ok(Some(_)) = self
                .try_fetch_and_mount_archive(
                    clean_id,
                    hint_ver,
                    hint_sha,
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
    /// 2. Persistent bounded disk cache hit (`< 2 ms`, single hash, zero network RTTs).
    /// 3. Single-RTT `.fapp` ZIP download + `spawn_blocking` unpack for multi-file (`file_count > 1`)
    ///    or compact (`<= 16 MiB`) packages — mounting every file at once with single-pass SHA-256!
    /// 4. Graceful fallback to single-entry streaming (`/apps/stream/...`) if archive fetch is unavailable.
    pub async fn hydrate_remote_fapp(
        self: &Arc<Self>,
        req: RemoteFappMountRequest,
    ) -> Result<RamMountedAppSummary, String> {
        let clean_id = req.app_id.trim().to_string();
        if !is_valid_app_id(&clean_id) {
            return Err(format!("invalid app_id `{}`", req.app_id));
        }
        let hint = self.remote_app_hint(&clean_id);
        let clean_ver = if !req.version.trim().is_empty() {
            req.version.trim().to_string()
        } else {
            hint.as_ref().map(|h| h.version.clone()).unwrap_or_default()
        };
        let eff_sha = if !req.package_sha256.trim().is_empty() {
            req.package_sha256.trim().to_ascii_lowercase()
        } else {
            hint.and_then(|h| h.expected_sha256).unwrap_or_default()
        };
        let disk_cache = req.disk_cache.or_else(|| self.disk_cache());
        let archive_fetcher = self.resolve_archive_fetcher(req.archive_fetcher);
        let existing_partial = match self.get(&clean_id) {
            Some(existing)
                if (clean_ver.is_empty() || existing.version == clean_ver)
                    && (eff_sha.is_empty()
                        || existing.package_sha256.eq_ignore_ascii_case(&eff_sha)) =>
            {
                if existing.is_archive_complete()
                    || (disk_cache.is_none() && archive_fetcher.is_none())
                {
                    self.seed_poster_from_ram_app(&existing, None);
                    self.notify_mounted(&existing);
                    return Ok(existing.summary());
                }
                Some(existing)
            }
            _ => None,
        };

        if let Some(ref cache) = disk_cache
            && let Some((prehashed, verified_tag)) =
                lookup_cached_archive(cache, &clean_id, &clean_ver, &eff_sha).await
        {
            let sha_ok = eff_sha.is_empty() || prehashed.matches_sha256_ct(&eff_sha);
            if sha_ok {
                let trusted_fast = verified_tag.as_deref()
                    == Some(req.verification_policy.policy_fingerprint().as_str())
                    && (eff_sha.len() == 64 || eff_sha.is_empty());
                let mounted = if trusted_fast {
                    self.mount_trusted_cached_fapp_preverified_async(
                        Some(clean_id.clone()),
                        prehashed,
                        req.verification_policy.clone(),
                    )
                    .await
                } else {
                    self.mount_ram_fapp_prehashed_async(
                        Some(clean_id.clone()),
                        prehashed,
                        req.verification_policy.clone(),
                    )
                    .await
                };
                if let Ok(summary) = mounted {
                    return Ok(summary);
                }
            }
        }

        let prefer_archive = existing_partial.is_some()
            || should_prefer_single_rtt_archive(req.file_count, req.archive_size_bytes);
        let enforce_cap = existing_partial.is_none();
        let mut archive_tried = false;
        let mut last_archive_err: Option<String> = None;
        if prefer_archive && let Some(ref fetcher) = archive_fetcher {
            archive_tried = true;
            match self
                .try_fetch_and_mount_archive(
                    &clean_id,
                    &clean_ver,
                    &eff_sha,
                    enforce_cap,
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
        if let Some(existing) = existing_partial {
            self.seed_poster_from_ram_app(&existing, None);
            self.notify_mounted(&existing);
            return Ok(existing.summary());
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
                package_sha256: eff_sha,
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
                    &eff_sha,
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
