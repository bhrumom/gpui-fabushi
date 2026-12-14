//! Single-RTT multi-file `.fapp` ZIP hydration, persistent disk-cache lookup, and singleflight
//! bulk archive upgrade for [`super::ram_stream::RamFappMountStore`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Bytes;

use crate::apps::infer_mime_type;
use crate::apps::interactive_spec::InteractivePluginSpec;
use crate::apps::manifest::{FABUSHI_FAPP_MIME_TYPE, FabushiAppManifestV1, is_valid_app_id};
use crate::apps::package::{
    FappVerificationPolicy, inspect_and_verify_fapp, sha256_hex, verify_bytes_sha256_ct,
};

use super::disk_cache::{SceneDiskCache, SceneDiskCacheKey};
use super::ram_stream::{
    RamFappMountStore, RamMountedApp, RamMountedAppSummary, RamMountedAsset, RamStreamMountSpec,
    RemoteStreamAssetFetcher,
};

/// Maximum compressed `.fapp` archive size eligible for single-RTT bulk ZIP RAM mount (16 MiB).
pub const MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;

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
) -> Option<Vec<u8>> {
    let hit = if !package_sha256.trim().is_empty() {
        cache
            .get(SceneDiskCacheKey::new(
                app_id,
                version,
                package_sha256.trim(),
            ))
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
        .map(|e| e.bytes)
}

async fn persist_archive_to_disk(
    cache: &SceneDiskCache,
    app_id: &str,
    version: &str,
    package_sha256: &str,
    bytes: Vec<u8>,
    etag: Option<String>,
) {
    let key = SceneDiskCacheKey::new(app_id, version, package_sha256);
    let _ = cache
        .put(
            key,
            bytes,
            etag,
            Some(FABUSHI_FAPP_MIME_TYPE.to_string()),
            None,
        )
        .await;
}

impl RamMountedApp {
    /// Singleflight single-RTT archive upgrade: on the first sub-asset miss of a streamed app,
    /// loads the `.fapp` ZIP from disk cache or in 1 HTTP request, unpacks & verifies all files
    /// in `spawn_blocking`, and mounts them all at once (eliminating up to 195 sequential RTTs).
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
            Some(cache) => {
                lookup_cached_archive(cache, &self.app_id, &self.version, &self.package_sha256)
                    .await
                    .filter(|b| b.len() <= MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES)
            }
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
        let bytes_for_cache = (!from_disk && disk_cache.is_some()).then(|| raw_bytes.clone());
        let unpacked = tokio::task::spawn_blocking(move || {
            let verified = inspect_and_verify_fapp(&raw_bytes, &policy)
                .map_err(|e| format!("ram archive upgrade failed: {e}"))?;
            if !verified.manifest.id.eq_ignore_ascii_case(&expected_app_id) {
                return Err("archive manifest id mismatch".to_string());
            }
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
            Ok::<(String, Vec<(String, RamMountedAsset)>), String>((
                verified.package_sha256,
                extracted,
            ))
        })
        .await;

        let Ok(Ok((pkg_sha, extracted))) = unpacked else {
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
        if let (Some(cache), Some(archive_bytes)) = (&disk_cache, bytes_for_cache) {
            persist_archive_to_disk(
                cache,
                &self.app_id,
                &self.version,
                &pkg_sha,
                archive_bytes,
                fetched_etag,
            )
            .await;
        }
        true
    }
}

impl RamFappMountStore {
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
        let summary = self
            .mount_ram_fapp_bytes_async(Some(app_id.to_string()), archive.bytes, policy)
            .await?;
        if let (Some(cache), Some(archive_bytes)) = (disk_cache, bytes_for_cache) {
            persist_archive_to_disk(
                cache,
                &summary.app_id,
                &summary.version,
                &summary.package_sha256,
                archive_bytes,
                archive.etag,
            )
            .await;
        }
        Ok(Some(summary))
    }

    /// Hydrates a remote `.fapp` into RAM using the fastest available path:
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
                self.notify_mounted(&existing);
                return Ok(existing.summary());
            }
        }

        let disk_cache = req.disk_cache.or_else(|| self.disk_cache());
        let archive_fetcher = req.archive_fetcher.or_else(|| self.archive_fetcher());

        if let Some(ref cache) = disk_cache
            && let Some(cached_bytes) =
                lookup_cached_archive(cache, &clean_id, &clean_ver, &req.package_sha256).await
            && let Ok(summary) = self
                .mount_ram_fapp_bytes_async(
                    Some(clean_id.clone()),
                    cached_bytes,
                    req.verification_policy.clone(),
                )
                .await
        {
            return Ok(summary);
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
            return self.mount_ram_stream_index(RamStreamMountSpec {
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
            });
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
}

const WORLD_META_CACHE_CONTROL: &str = "private, max-age=30";

struct WorldSourceHtml {
    slug: String,
    title: String,
    source_sha256: String,
    tour_duration_secs: f32,
    raw_html_bytes: Bytes,
}

fn resolve_world_source_html(
    state: &super::runtime_server::RuntimeServerState,
    app_id: &str,
) -> Option<WorldSourceHtml> {
    if let Some(ram_app) = state.ram_store.get(app_id)
        && let Some(asset) = ram_app.entry_asset()
    {
        let title = ram_app
            .manifest
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| ram_app.slug.clone());
        let tour_secs = ram_app.tour_hint().and_then(|t| t.duration_secs).unwrap_or(0.0);
        return Some(WorldSourceHtml {
            slug: ram_app.slug.clone(),
            title,
            source_sha256: asset.sha256,
            tour_duration_secs: tour_secs,
            raw_html_bytes: asset.bytes,
        });
    }
    if let Some(inst) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer))
        && let Some(rec) = inst.get_installed_arc(app_id)
    {
        let web_index = rec.manifest.entry.web_index.as_deref().unwrap_or("ui/web/index.html");
        if let Ok(asset) = inst.resolve_verified_asset_arc(app_id, web_index) {
            let tour_secs = rec
                .manifest
                .interactive
                .as_ref()
                .and_then(|i| i.tour.as_ref())
                .and_then(|t| t.duration_secs)
                .unwrap_or(0.0);
            return Some(WorldSourceHtml {
                slug: rec.manifest.slug.clone(),
                title: rec.manifest.name.clone(),
                source_sha256: asset.sha256.clone(),
                tour_duration_secs: tour_secs,
                raw_html_bytes: asset.to_shared_bytes(),
            });
        }
    }
    let clean_slug = super::sanitize_scene_slug(app_id);
    state
        .scene_html_snapshot(&clean_slug)
        .map(|(slug, title, sha, html)| WorldSourceHtml {
            slug,
            title,
            source_sha256: sha,
            tour_duration_secs: 0.0,
            raw_html_bytes: Bytes::from(html.into_bytes()),
        })
}

fn lookup_world_store_sync(
    store: &crate::world_engine::WorldEngineStore,
    app_id: &str,
    sha_opt: Option<&str>,
) -> (bool, Option<String>, Option<crate::world_engine::ScenePerfProfile>) {
    let ready_key = [sha_opt, Some(app_id)]
        .into_iter()
        .flatten()
        .find(|k| store.contains_world(k))
        .map(str::to_string);
    let profile = [sha_opt, Some(app_id)]
        .into_iter()
        .flatten()
        .find_map(|k| store.get_perf_profile(k).ok().flatten());
    (ready_key.is_some(), ready_key, profile)
}

/// Serves local AOT `ScenePerfProfile` & `.fbworld` readiness metadata (`GET /s/{tok}/world-meta/{app_id}`).
pub(super) async fn serve_world_meta(
    axum::extract::State(state): axum::extract::State<Arc<super::runtime_server::RuntimeServerState>>,
    axum::extract::Path((token, app_id)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean_id = app_id.trim().to_string();
    if clean_id.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let source_opt = resolve_world_source_html(&state, &clean_id);
    let world_store = state.world_store.read().clone();
    let sha_opt = source_opt.as_ref().map(|s| s.source_sha256.clone());

    let (fbworld_ready, world_key, cached_profile) = if let Some(ref store) = world_store {
        let (store_bg, id_bg, sha_bg) = (Arc::clone(store), clean_id.clone(), sha_opt.clone());
        tokio::task::spawn_blocking(move || {
            lookup_world_store_sync(&store_bg, &id_bg, sha_bg.as_deref())
        })
        .await
        .unwrap_or((false, None, None))
    } else {
        (false, None, None)
    };

    let mut profile = match cached_profile {
        Some(mut p) => {
            p.fbworld_ready = p.fbworld_ready || fbworld_ready;
            Some(p)
        }
        None => match source_opt {
            Some(src) => {
                let raw_html_len = src.raw_html_bytes.len();
                let (id_bg, store_bg) = (clean_id.clone(), world_store.clone());
                let compute = move || {
                    let html = String::from_utf8_lossy(&src.raw_html_bytes);
                    let mut p = crate::world_engine::profile_scene_html(
                        &id_bg,
                        &src.slug,
                        &src.title,
                        &src.source_sha256,
                        &html,
                        src.tour_duration_secs,
                    );
                    p.fbworld_ready = fbworld_ready;
                    if let Some(ref store) = store_bg {
                        let _ = store.put_perf_profile(&src.source_sha256, &p);
                        let _ = store.put_perf_profile(&id_bg, &p);
                    }
                    p
                };
                if raw_html_len
                    >= super::fapp_serve::HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES
                    || world_store.is_some()
                {
                    tokio::task::spawn_blocking(compute).await.ok()
                } else {
                    Some(compute())
                }
            }
            None => None,
        },
    };
    if profile.is_none() && !fbworld_ready {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(ref mut p) = profile {
        p.fbworld_ready = p.fbworld_ready || fbworld_ready;
    }

    let payload = serde_json::json!({
        "ok": true,
        "appId": clean_id,
        "fbworldReady": fbworld_ready,
        "worldCacheKey": world_key.or(sha_opt),
        "preparedCacheEpoch": state.response_cache.cache_epoch(),
        "activeDprMode": state.active_dpr_mode().as_str(),
        "profile": profile,
        "storeTelemetry": world_store.as_ref().map(|s| s.telemetry()),
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    super::fapp_cache::security_headers_bytes_response(
        StatusCode::OK,
        "application/json; charset=utf-8",
        Bytes::from(bytes),
        None,
        None,
        Some(WORLD_META_CACHE_CONTROL),
    )
}

/// Serves a cached `.fbworld` zero-copy binary archive (`GET /s/{tok}/fbworld/{app_id}`).
pub(super) async fn serve_fbworld_binary(
    axum::extract::State(state): axum::extract::State<Arc<super::runtime_server::RuntimeServerState>>,
    axum::extract::Path((token, app_id)): axum::extract::Path<(String, String)>,
    req_headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(store) = state.world_store.read().clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let clean_id = app_id.trim().to_string();
    let sha_opt = resolve_world_source_html(&state, &clean_id).map(|s| s.source_sha256);
    let archive = tokio::task::spawn_blocking(move || {
        [sha_opt.as_deref(), Some(clean_id.as_str())]
            .into_iter()
            .flatten()
            .find_map(|k| store.get_world(k).ok().flatten())
    })
    .await
    .ok()
    .flatten();
    let Some(archive) = archive else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let sha = archive.content_sha256_hex();
    let etag = format!("\"fbworld-{}\"", &sha[..sha.len().min(24)]);
    super::fapp_cache::cached_immutable_asset_response(
        Bytes::copy_from_slice(archive.as_bytes()),
        "application/octet-stream",
        &etag,
        &req_headers,
    )
}
