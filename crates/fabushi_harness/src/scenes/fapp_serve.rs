//! Loopback multi-file `.fapp` asset, cover thumbnail, & JSON-RPC serving for
//! [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Serves SHA-256 verified offline & RAM-mounted `.fapp` bundles on
//! `http://127.0.0.1:<port>/s/<token>/fapp/<app_id>/` (and canonical `/apps/<app_id>/` aliases):
//! - Checks L1 RAM (`PreparedResponseCache::get_html`) then L2 persistent disk cache
//!   (`~/.fabushi/cache/scenes_prepared/`) **before** UTF-8 decoding or capability scanning
//! - Cooperates with proactive background AOT pre-prepare in [`super::ram_stream`] so WebView
//!   navigation achieves 100% L1 RAM hits (~0.1 ms)
//! - Emits strong `ETag` + `Cache-Control: public, max-age=31536000, immutable` on static assets

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::Value;

use crate::apps::installer::{FabushiAppInstaller, InstalledAppRecord, VerifiedAsset};

use super::fapp_cache::{
    IMMUTABLE_ASSET_CACHE_CONTROL, PreparedHtmlCacheKey, PreparedResponseCache,
    RewrittenJsCacheKey, cached_html_response, if_none_match_matches, not_modified_response,
    parse_bool_query, security_headers_bytes_response,
};
pub use super::fapp_serve_helpers::{
    SceneRuntimeCapability, build_fapp_head_bridge_script, build_fapp_loopback_csp,
    detect_scene_runtime_capability, resolve_effective_fapp_playback,
    rewrite_fapp_html_root_paths, rewrite_fapp_html_root_paths_cow, tour_hint_from_manifest,
};
pub(super) use super::fapp_serve_profile::{
    handle_fapp_rpc, map_installer_err_status, resolve_bundle_perf_profile,
    resolve_fapp_asset_with_fallback, resolve_html_source_meta, serve_fapp_cover,
    source_may_need_multi_file_profile,
};
use super::ram_stream::{RamMountedApp, RamMountedAsset};
use super::runtime_html::{
    PREPARED_TOKEN_PLACEHOLDER, PreScannedSceneHtml, PreparedHtmlOutput, SceneInteractionMode,
    build_fapp_html_etag, epoch_etag_tag, finalize_prepared_html, is_patchable_session_token,
    rewrite_js_vendor_if_needed,
};
use super::scene_profiler::MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES;
use super::runtime_server::RuntimeServerState;
use super::tour_bridge::{SceneDprMode, SceneHostBridgeConfig};

/// Byte threshold (`128 KiB`) above which HTML/JS capability scanning & rewriting are offloaded
/// onto `tokio::task::spawn_blocking` to prevent stalling Tokio async worker threads.
pub(super) const HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES: usize = 128 * 1024;

#[cfg(test)]
fn test_html_prepare_counts()
-> &'static parking_lot::Mutex<std::collections::HashMap<String, (usize, usize)>> {
    static COUNTS: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<String, (usize, usize)>>,
    > = std::sync::OnceLock::new();
    COUNTS.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
pub(super) fn record_test_html_prepare(app_id: &str) {
    test_html_prepare_counts()
        .lock()
        .entry(app_id.to_string())
        .or_default()
        .0 += 1;
}

/// Async JSON-RPC handler invoked for `POST /s/{token}/fapp-rpc/{app_id}` (`fabushi.host.v1`).
pub type FappRpcHandler = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Value> + Send>> + Send + Sync,
>;

pub(super) struct FappHostBinding {
    pub installer: Arc<FabushiAppInstaller>,
    pub rpc_handler: Option<FappRpcHandler>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct FappServeQuery {
    #[serde(default)]
    pub interaction: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub autoplay_tour: Option<String>,
    #[serde(default)]
    pub autoplay: Option<String>,
    #[serde(default)]
    pub muted: Option<String>,
    #[serde(default)]
    pub preload: Option<String>,
    #[serde(default)]
    pub dpr: Option<String>,
}

impl FappServeQuery {
    fn effective_interaction(&self) -> Option<&str> {
        self.interaction.as_deref().or(self.mode.as_deref())
    }

    fn effective_autoplay(&self) -> Option<&str> {
        self.autoplay_tour.as_deref().or(self.autoplay.as_deref())
    }

    fn parse_runtime_flags(&self) -> (bool, bool, SceneDprMode) {
        let muted = parse_bool_query(self.muted.as_deref(), false);
        let preload = parse_bool_query(self.preload.as_deref(), false);
        let dpr = self
            .dpr
            .as_deref()
            .map(SceneDprMode::parse_str)
            .unwrap_or(SceneDprMode::Auto);
        (muted, preload, dpr)
    }
}

fn installed_web_index(rec: &InstalledAppRecord) -> &str {
    rec.manifest
        .entry
        .web_index
        .as_deref()
        .unwrap_or("ui/web/index.html")
}

#[derive(Clone)]
pub(super) enum HtmlCapabilitySource {
    Installed {
        rec: Arc<InstalledAppRecord>,
        installer: Arc<FabushiAppInstaller>,
    },
    Ram(Arc<RamMountedApp>),
}

struct PreparedHtmlJob {
    source: HtmlCapabilitySource,
    app_id: String,
    slug: String,
    sha256: String,
    raw_bytes: Bytes,
    token: String,
    interaction_mode: SceneInteractionMode,
    autoplay_tour: bool,
    muted: bool,
    preload: bool,
    dpr: SceneDprMode,
}

fn execute_prepared_html_job(
    job: PreparedHtmlJob,
    slot: &'static str,
    epoch: &str,
    want_disk_template: bool,
    cache: &PreparedResponseCache,
) -> PreparedHtmlOutput {
    #[cfg(test)]
    record_test_html_prepare(&job.app_id);

    let raw_html = String::from_utf8_lossy(&job.raw_bytes);
    let (capability, is_playable_game, tour_hint, csp) =
        resolve_html_source_meta(&job.source, &raw_html);
    let profile = resolve_bundle_perf_profile(&job.source, &raw_html, cache);
    let use_placeholder = want_disk_template
        && is_patchable_session_token(&job.token)
        && !raw_html.contains(PREPARED_TOKEN_PLACEHOLDER);
    let active_tok = if use_placeholder {
        PREPARED_TOKEN_PLACEHOLDER
    } else {
        job.token.as_str()
    };

    let app_prefix = format!("/s/{active_tok}/fapp/{}", job.app_id);
    let rpc_url = format!("/s/{active_tok}/fapp-rpc/{}", job.app_id);
    let vendor_url = format!("/s/{active_tok}/vendor/three@0.180.0/three.module.js");
    let events_url = format!("/s/{active_tok}/events");

    let rewritten = rewrite_fapp_html_root_paths_cow(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);
    let scanned =
        PreScannedSceneHtml::scan_with_profile(rewritten.as_ref(), &vendor_url, true, profile);
    let prepared = scanned.render_variant(
        Some(&head_bridge),
        &SceneHostBridgeConfig {
            scene_slug: &job.slug,
            events_url: &events_url,
            autoplay_tour: job.autoplay_tour,
            interaction_mode: job.interaction_mode,
            tour_hint,
            is_playable_game,
            initial_muted: job.muted,
            preload: job.preload,
            dpr_mode: job.dpr,
            capability,
        },
    );
    let etag_prefix = if slot == "ram-partial" {
        "fapp-html-partial"
    } else {
        "fapp-html"
    };
    let etag = build_fapp_html_etag(
        etag_prefix,
        &job.sha256,
        &epoch_etag_tag(epoch),
        job.interaction_mode,
        job.autoplay_tour,
        job.muted,
        job.preload,
        job.dpr,
    );
    finalize_prepared_html(prepared, &job.token, use_placeholder, etag, csp)
}

struct SingleflightHtmlGuard {
    state: Arc<RuntimeServerState>,
    key: PreparedHtmlCacheKey,
    tx: tokio::sync::watch::Sender<bool>,
}

impl Drop for SingleflightHtmlGuard {
    fn drop(&mut self) {
        self.state.aot_in_flight.lock().remove(&self.key);
        let _ = self.tx.send(true);
    }
}

async fn render_prepared_fapp_html(
    state: &Arc<RuntimeServerState>,
    slot: &'static str,
    job: PreparedHtmlJob,
    req_headers: &HeaderMap,
) -> Response {
    let cache_key = PreparedHtmlCacheKey {
        app_or_slug: job.app_id.clone(),
        slot,
        sha256: job.sha256.clone(),
        interaction: job.interaction_mode,
        autoplay_tour: job.autoplay_tour,
        muted: job.muted,
        preload: job.preload,
        dpr: job.dpr,
    };

    // L1 RAM fast path: zero UTF-8 decode, zero capability scan, zero HTML rewrite.
    if let Some(cached) = state.response_cache.get_html(&cache_key) {
        return cached_html_response(cached, req_headers);
    }

    // Lost-wakeup-proof singleflight: if a background AOT worker or concurrent HTTP GET is
    // already preparing this exact key, await its watch completion and serve from L1 RAM!
    let sf_guard = loop {
        enum ClaimResult {
            Hit(super::fapp_cache::CachedPreparedHtml),
            Wait(tokio::sync::watch::Receiver<bool>),
            Claimed(tokio::sync::watch::Sender<bool>),
        }
        let outcome = {
            let mut inflight = state.aot_in_flight.lock();
            if let Some(cached) = state.response_cache.get_html(&cache_key) {
                ClaimResult::Hit(cached)
            } else if let Some(rx) = inflight.get(&cache_key) {
                ClaimResult::Wait(rx.clone())
            } else {
                let (tx, rx) = tokio::sync::watch::channel(false);
                inflight.insert(cache_key.clone(), rx);
                ClaimResult::Claimed(tx)
            }
        };
        match outcome {
            ClaimResult::Hit(cached) => return cached_html_response(cached, req_headers),
            ClaimResult::Wait(mut rx) => {
                let _ = rx.wait_for(|&done| done).await;
                if let Some(cached) = state.response_cache.get_html(&cache_key) {
                    return cached_html_response(cached, req_headers);
                }
            }
            ClaimResult::Claimed(tx) => {
                break SingleflightHtmlGuard {
                    state: Arc::clone(state),
                    key: cache_key.clone(),
                    tx,
                };
            }
        }
    };

    let allow_disk_cache = slot != "ram-partial";
    // L2 persistent disk fast path (`~/.fabushi/cache/scenes_prepared/`): < 1 ms, zero HTML scan!
    if allow_disk_cache
        && let Some(cached) = state.response_cache.get_html_disk(&cache_key, &job.token).await
    {
        drop(sf_guard);
        return cached_html_response(cached, req_headers);
    }

    let epoch = state.response_cache.cache_epoch();
    let want_disk = allow_disk_cache && state.response_cache.has_disk_cache();
    let should_offload = job.raw_bytes.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES
        || source_may_need_multi_file_profile(
            &job.source,
            job.raw_bytes.len(),
            &state.response_cache,
        );
    let out = if should_offload {
        #[cfg(test)]
        {
            test_html_prepare_counts()
                .lock()
                .entry(job.app_id.clone())
                .or_default()
                .1 += 1;
        }
        let epoch_bg = epoch.clone();
        let state_bg = Arc::clone(state);
        match tokio::task::spawn_blocking(move || {
            execute_prepared_html_job(job, slot, &epoch_bg, want_disk, &state_bg.response_cache)
        })
        .await
        {
            Ok(res) => res,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        execute_prepared_html_job(job, slot, &epoch, want_disk, &state.response_cache)
    };

    state
        .response_cache
        .insert_html(cache_key.clone(), out.cached.clone());
    drop(sf_guard);

    // Fire-and-forget L2 `.fprep` persistence AFTER serving from L1 RAM (zero fsync blocking HTTP!).
    if let Some(tpl) = out.disk_template {
        let state_bg = Arc::clone(state);
        let etag_bg = out.cached.etag.clone();
        state.spawn_background_disk_write(move || {
            state_bg.response_cache.put_html_disk_sync(
                &cache_key,
                &epoch,
                &etag_bg,
                &tpl.csp,
                &tpl.template_bytes,
                &tpl.token_offsets,
            );
        });
    }

    cached_html_response(out.cached, req_headers)
}

async fn render_fapp_html_response(
    state: &Arc<RuntimeServerState>,
    installer: &Arc<FabushiAppInstaller>,
    rec: &Arc<InstalledAppRecord>,
    asset: &Arc<VerifiedAsset>,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let (interaction_mode, autoplay_tour) = resolve_effective_fapp_playback(
        &rec.manifest,
        query.effective_interaction(),
        query.effective_autoplay(),
    );
    let (muted, preload, dpr) = query.parse_runtime_flags();
    state.observe_request_prefs(
        query.dpr.is_some().then_some(dpr),
        query.muted.is_some().then_some(muted),
        preload,
    );

    render_prepared_fapp_html(
        state,
        rec.active_slot.dir_name(),
        PreparedHtmlJob {
            source: HtmlCapabilitySource::Installed {
                rec: Arc::clone(rec),
                installer: Arc::clone(installer),
            },
            app_id: rec.app_id.clone(),
            slug: rec.manifest.slug.clone(),
            sha256: asset.sha256.clone(),
            raw_bytes: asset.to_shared_bytes(),
            token: state.token.clone(),
            interaction_mode,
            autoplay_tour,
            muted,
            preload,
            dpr,
        },
        req_headers,
    )
    .await
}

async fn render_ram_app_html_response(
    state: &Arc<RuntimeServerState>,
    ram_app: &Arc<RamMountedApp>,
    asset: &RamMountedAsset,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let (interaction_mode, autoplay_tour) = ram_app.resolve_playback(
        query.effective_interaction(),
        query.effective_autoplay(),
    );
    let (muted, preload, dpr) = query.parse_runtime_flags();
    state.observe_request_prefs(
        query.dpr.is_some().then_some(dpr),
        query.muted.is_some().then_some(muted),
        preload,
    );

    let slot = if !ram_app.is_archive_complete()
        && asset.bytes.len() < MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES
    {
        "ram-partial"
    } else {
        "ram"
    };

    render_prepared_fapp_html(
        state,
        slot,
        PreparedHtmlJob {
            source: HtmlCapabilitySource::Ram(Arc::clone(ram_app)),
            app_id: ram_app.app_id.clone(),
            slug: ram_app.slug.clone(),
            sha256: asset.sha256.clone(),
            raw_bytes: asset.bytes.clone(),
            token: state.token.clone(),
            interaction_mode,
            autoplay_tour,
            muted,
            preload,
            dpr,
        },
        req_headers,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn serve_js_or_raw_asset(
    state: &Arc<RuntimeServerState>,
    app_id: &str,
    slot: &'static str,
    rel_path: &str,
    sha256: &str,
    mime_type: &str,
    raw_bytes: Bytes,
    req_headers: &HeaderMap,
) -> Response {
    let is_js = rel_path.ends_with(".js") || rel_path.ends_with(".mjs");
    let epoch = state.response_cache.cache_epoch();
    let etag = if is_js {
        format!(
            "\"fapp-asset-{}-{}\"",
            &sha256[..sha256.len().min(24)],
            epoch_etag_tag(&epoch),
        )
    } else {
        format!("\"fapp-asset-{}\"", &sha256[..sha256.len().min(24)])
    };
    if if_none_match_matches(req_headers, &etag) {
        return not_modified_response(&etag, IMMUTABLE_ASSET_CACHE_CONTROL);
    }

    let body_bytes = if is_js {
        let js_key = RewrittenJsCacheKey {
            app_id: app_id.to_string(),
            slot,
            sha256: sha256.to_string(),
        };
        if let Some(cached_js) = state.response_cache.get_js(&js_key) {
            cached_js
        } else if let Some(disk_js) = state.response_cache.get_js_disk(&js_key, &state.token).await
        {
            disk_js
        } else {
            let want_disk = state.response_cache.has_disk_cache();
            let tok = state.token.clone();
            let res = if raw_bytes.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES {
                match tokio::task::spawn_blocking(move || {
                    rewrite_js_vendor_if_needed(raw_bytes, &tok, want_disk)
                })
                .await
                {
                    Ok(r) => r,
                    Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            } else {
                rewrite_js_vendor_if_needed(raw_bytes, &tok, want_disk)
            };
            if res.did_rewrite {
                state.response_cache.insert_js(js_key.clone(), res.live_bytes.clone());
                if let Some((tpl, offsets)) = res.disk_template {
                    let state_bg = Arc::clone(state);
                    let etag_bg = etag.clone();
                    state.spawn_background_disk_write(move || {
                        state_bg.response_cache.put_js_disk_sync(
                            &js_key, &epoch, &etag_bg, &tpl, &offsets,
                        );
                    });
                }
            }
            res.live_bytes
        }
    } else {
        raw_bytes
    };

    security_headers_bytes_response(
        StatusCode::OK,
        mime_type,
        body_bytes,
        None,
        Some(&etag),
        Some(IMMUTABLE_ASSET_CACHE_CONTROL),
    )
}

pub(super) async fn load_installed_asset_blocking(
    installer: Arc<FabushiAppInstaller>,
    rec: Arc<InstalledAppRecord>,
    rel_path: String,
    with_fallback: bool,
) -> Result<Arc<VerifiedAsset>, StatusCode> {
    tokio::task::spawn_blocking(move || {
        if with_fallback {
            resolve_fapp_asset_with_fallback(&installer, &rec, &rel_path)
        } else {
            installer.resolve_verified_asset_arc(&rec.app_id, &rel_path)
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|err| map_installer_err_status(&err))
}

pub(super) async fn serve_fapp_index(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id)): Path<(String, String)>,
    Query(query): Query<FappServeQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) { return StatusCode::FORBIDDEN.into_response(); }
    if !parse_bool_query(query.preload.as_deref(), false) && state.is_aot_preprepare_enabled() {
        let _ = super::ram_stream_aot::resolve_and_prewarm_bidirectional_window(
            &state, &app_id, 1, false,
        );
    }
    if let Some(ram_app) = state.ram_store.get(&app_id)
        && let Some(asset) = ram_app.entry_asset()
    {
        state.ram_store.seed_poster_from_ram_app(&ram_app, None);
        return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers).await;
    }
    let Some(installer) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let web_index = installed_web_index(&rec).to_string();
    match load_installed_asset_blocking(Arc::clone(&installer), Arc::clone(&rec), web_index, false).await {
        Ok(asset) => render_fapp_html_response(&state, &installer, &rec, &asset, &query, &req_headers).await,
        Err(status) => status.into_response(),
    }
}

pub(super) async fn serve_fapp_asset(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id, rel_path)): Path<(String, String, String)>,
    Query(query): Query<FappServeQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) { return StatusCode::FORBIDDEN.into_response(); }
    let clean_rel = rel_path.trim().trim_start_matches('/').to_string();

    if let Some(ram_app) = state.ram_store.get(&app_id) {
        if clean_rel.is_empty() {
            return match ram_app.entry_asset() {
                Some(asset) => render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers).await,
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
        let Some(asset) = ram_app.resolve_or_fetch_asset(&clean_rel, &state.ram_store).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if asset.rel_path == ram_app.entry_rel_path || asset.mime_type.starts_with("text/html") {
            return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers).await;
        }
        return serve_js_or_raw_asset(
            &state, &ram_app.app_id, "ram", &asset.rel_path, &asset.sha256,
            &asset.mime_type, asset.bytes, &req_headers,
        ).await;
    }

    let Some(installer) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let web_index = installed_web_index(&rec).to_string();
    let (target_rel, use_fallback) = if clean_rel.is_empty() { (web_index.clone(), false) } else { (clean_rel, true) };
    let asset = match load_installed_asset_blocking(Arc::clone(&installer), Arc::clone(&rec), target_rel, use_fallback).await {
        Ok(asset) => asset,
        Err(status) => return status.into_response(),
    };
    if asset.rel_path == web_index || asset.mime_type.starts_with("text/html") {
        return render_fapp_html_response(&state, &installer, &rec, &asset, &query, &req_headers).await;
    }
    serve_js_or_raw_asset(
        &state, &rec.app_id, rec.active_slot.dir_name(), &asset.rel_path, &asset.sha256,
        &asset.mime_type, asset.to_shared_bytes(), &req_headers,
    ).await
}

#[cfg(test)]
#[path = "fapp_serve_tests.rs"]
mod tests;
