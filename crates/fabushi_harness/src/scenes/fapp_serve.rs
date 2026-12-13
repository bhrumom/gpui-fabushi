//! Loopback multi-file `.fapp` asset, cover thumbnail, & JSON-RPC serving for
//! [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Serves SHA-256 verified offline & RAM-mounted `.fapp` bundles on
//! `http://127.0.0.1:<port>/s/<token>/fapp/<app_id>/` (and canonical `/apps/<app_id>/` aliases):
//! - Checks `PreparedResponseCache::get_html` **before** UTF-8 decoding or capability scanning
//!   (eliminating up to 11.67 MB HTML scans on cache hits)
//! - Offloads multi-MB HTML/JS rewriting & capability scanning (`>= 128 KiB`) onto
//!   `tokio::task::spawn_blocking` so Tokio workers stay 100% responsive under burst load
//! - Emits strong `ETag` + `Cache-Control` headers (`304 Not Modified` on revalidation) so
//!   WebKit HTTP caching works seamlessly with `load_url_cached`

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::apps::installer::{
    FabushiAppInstaller, InstalledAppRecord, InstalledAppStatus, InstallerError, VerifiedAsset,
};

use super::fapp_cache::{
    CachedLoopbackCover, CachedPreparedHtml, HTML_CACHE_CONTROL, IMMUTABLE_ASSET_CACHE_CONTROL,
    PreparedHtmlCacheKey, RewrittenJsCacheKey, if_none_match_matches, not_modified_response,
    parse_bool_query, security_headers_bytes_response,
};
pub use super::fapp_serve_helpers::{
    SceneRuntimeCapability, build_fapp_head_bridge_script, build_fapp_loopback_csp,
    detect_scene_runtime_capability, resolve_effective_fapp_playback,
    rewrite_fapp_html_root_paths, rewrite_fapp_html_root_paths_cow, tour_hint_from_manifest,
};
use super::ram_stream::{RamMountedApp, RamMountedAsset};
use super::runtime_html::{
    SceneInteractionMode, prepare_scene_html_with_options, rewrite_threejs_vendor_urls_cow,
};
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
}

fn map_installer_err_status(err: &InstallerError) -> StatusCode {
    match err {
        InstallerError::AppNotFound { .. } | InstallerError::AssetNotFound { .. } => {
            StatusCode::NOT_FOUND
        }
        InstallerError::AppQuarantined { .. }
        | InstallerError::InvalidAssetPath { .. }
        | InstallerError::AssetIntegrityFailed { .. } => StatusCode::FORBIDDEN,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn resolve_fapp_asset_with_fallback(
    installer: &FabushiAppInstaller,
    rec: &InstalledAppRecord,
    rel_path: &str,
) -> Result<Arc<VerifiedAsset>, InstallerError> {
    match installer.resolve_verified_asset_arc(&rec.app_id, rel_path) {
        Ok(asset) => Ok(asset),
        Err(InstallerError::AssetNotFound { .. }) => {
            let clean = rel_path.trim().trim_start_matches('/');
            if clean.is_empty() {
                return Err(InstallerError::AssetNotFound {
                    app_id: rec.app_id.clone(),
                    rel_path: rel_path.to_string(),
                });
            }
            if let Some(web_index) = rec.manifest.entry.web_index.as_deref()
                && let Some((parent, _)) = web_index.rsplit_once('/')
                && !parent.is_empty()
                && !clean.starts_with(&format!("{parent}/"))
            {
                let candidate = format!("{parent}/{clean}");
                if let Ok(asset) = installer.resolve_verified_asset_arc(&rec.app_id, &candidate) {
                    return Ok(asset);
                }
            }
            if !clean.starts_with("ui/web/") {
                let candidate = format!("ui/web/{clean}");
                if let Ok(asset) = installer.resolve_verified_asset_arc(&rec.app_id, &candidate) {
                    return Ok(asset);
                }
            }
            Err(InstallerError::AssetNotFound {
                app_id: rec.app_id.clone(),
                rel_path: rel_path.to_string(),
            })
        }
        Err(other) => Err(other),
    }
}

enum HtmlCapabilitySource {
    Installed(Arc<InstalledAppRecord>),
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

fn execute_prepared_html_job(job: PreparedHtmlJob) -> CachedPreparedHtml {
    #[cfg(test)]
    {
        test_html_prepare_counts()
            .lock()
            .entry(job.app_id.clone())
            .or_default()
            .0 += 1;
    }

    let raw_html = String::from_utf8_lossy(&job.raw_bytes);
    let (capability, is_playable_game, tour_hint, csp) = match &job.source {
        HtmlCapabilitySource::Installed(rec) => {
            let cap = detect_scene_runtime_capability(&raw_html, Some(&rec.manifest));
            let is_game = cap == SceneRuntimeCapability::KeyboardGame
                || rec
                    .manifest
                    .interactive
                    .as_ref()
                    .is_some_and(|i| i.asset_kind.is_game());
            (
                cap,
                is_game,
                tour_hint_from_manifest(&rec.manifest),
                build_fapp_loopback_csp(&rec.manifest),
            )
        }
        HtmlCapabilitySource::Ram(ram_app) => {
            let cap = ram_app.detect_capability(&raw_html);
            let is_game =
                cap == SceneRuntimeCapability::KeyboardGame || ram_app.is_playable_game();
            (cap, is_game, ram_app.tour_hint(), ram_app.csp_header())
        }
    };

    let app_prefix = format!("/s/{}/fapp/{}", job.token, job.app_id);
    let rpc_url = format!("/s/{}/fapp-rpc/{}", job.token, job.app_id);
    let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", job.token);
    let events_url = format!("/s/{}/events", job.token);

    let rewritten = rewrite_fapp_html_root_paths_cow(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);

    let prepared = prepare_scene_html_with_options(
        rewritten.as_ref(),
        &vendor_url,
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
    let etag = format!(
        "\"fapp-html-{}-{}-{}-{}-{}-{}\"",
        &job.sha256[..job.sha256.len().min(16)],
        job.interaction_mode.as_str(),
        u8::from(job.autoplay_tour),
        u8::from(job.muted),
        u8::from(job.preload),
        job.dpr.as_str(),
    );
    CachedPreparedHtml {
        body: Bytes::from(prepared.into_bytes()),
        etag,
        csp,
    }
}

async fn render_prepared_fapp_html(
    state: &RuntimeServerState,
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

    // Fast path: check prepared HTML cache BEFORE UTF-8 decoding or capability scanning.
    if let Some(cached) = state.response_cache.get_html(&cache_key) {
        if if_none_match_matches(req_headers, &cached.etag) {
            return not_modified_response(&cached.etag, HTML_CACHE_CONTROL);
        }
        return security_headers_bytes_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            cached.body,
            Some(&cached.csp),
            Some(&cached.etag),
            Some(HTML_CACHE_CONTROL),
        );
    }

    let prepared = if job.raw_bytes.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES {
        #[cfg(test)]
        {
            test_html_prepare_counts()
                .lock()
                .entry(job.app_id.clone())
                .or_default()
                .1 += 1;
        }
        match tokio::task::spawn_blocking(move || execute_prepared_html_job(job)).await {
            Ok(res) => res,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        execute_prepared_html_job(job)
    };

    state.response_cache.insert_html(cache_key, prepared.clone());
    if if_none_match_matches(req_headers, &prepared.etag) {
        return not_modified_response(&prepared.etag, HTML_CACHE_CONTROL);
    }
    security_headers_bytes_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        prepared.body,
        Some(&prepared.csp),
        Some(&prepared.etag),
        Some(HTML_CACHE_CONTROL),
    )
}

async fn render_fapp_html_response(
    state: &RuntimeServerState,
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
    let muted = parse_bool_query(query.muted.as_deref(), false);
    let preload = parse_bool_query(query.preload.as_deref(), false);
    let dpr = query
        .dpr
        .as_deref()
        .map(SceneDprMode::parse_str)
        .unwrap_or(SceneDprMode::Auto);

    render_prepared_fapp_html(
        state,
        rec.active_slot.dir_name(),
        PreparedHtmlJob {
            source: HtmlCapabilitySource::Installed(Arc::clone(rec)),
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
    state: &RuntimeServerState,
    ram_app: &Arc<RamMountedApp>,
    asset: &RamMountedAsset,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let (interaction_mode, autoplay_tour) = ram_app.resolve_playback(
        query.effective_interaction(),
        query.effective_autoplay(),
    );
    let muted = parse_bool_query(query.muted.as_deref(), false);
    let preload = parse_bool_query(query.preload.as_deref(), false);
    let dpr = query
        .dpr
        .as_deref()
        .map(SceneDprMode::parse_str)
        .unwrap_or(SceneDprMode::Auto);

    render_prepared_fapp_html(
        state,
        "ram",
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

fn rewrite_js_vendor_if_needed(raw_bytes: Bytes, vendor_url: &str) -> (Bytes, bool) {
    if let Ok(js_str) = std::str::from_utf8(&raw_bytes)
        && (js_str.contains("three@") || js_str.contains("/api/v1/fabushi/scenes/vendor/"))
    {
        match rewrite_threejs_vendor_urls_cow(js_str, vendor_url) {
            Cow::Owned(rewritten) => (Bytes::from(rewritten.into_bytes()), true),
            Cow::Borrowed(_) => (raw_bytes, false),
        }
    } else {
        (raw_bytes, false)
    }
}

async fn serve_js_or_raw_asset(
    state: &RuntimeServerState,
    app_id: &str,
    slot: &'static str,
    rel_path: &str,
    sha256: &str,
    mime_type: &str,
    raw_bytes: Bytes,
    req_headers: &HeaderMap,
) -> Response {
    let etag = format!("\"fapp-asset-{}\"", &sha256[..sha256.len().min(24)]);
    if if_none_match_matches(req_headers, &etag) {
        return not_modified_response(&etag, IMMUTABLE_ASSET_CACHE_CONTROL);
    }

    let body_bytes = if rel_path.ends_with(".js") || rel_path.ends_with(".mjs") {
        let js_key = RewrittenJsCacheKey {
            app_id: app_id.to_string(),
            slot,
            sha256: sha256.to_string(),
        };
        if let Some(cached_js) = state.response_cache.get_js(&js_key) {
            cached_js
        } else {
            let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
            let (out_bytes, did_rewrite) =
                if raw_bytes.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES {
                    match tokio::task::spawn_blocking(move || {
                        rewrite_js_vendor_if_needed(raw_bytes, &vendor_url)
                    })
                    .await
                    {
                        Ok(res) => res,
                        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    }
                } else {
                    rewrite_js_vendor_if_needed(raw_bytes, &vendor_url)
                };
            if did_rewrite {
                state.response_cache.insert_js(js_key, out_bytes.clone());
            }
            out_bytes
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

pub(super) async fn serve_fapp_index(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id)): Path<(String, String)>,
    Query(query): Query<FappServeQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(ram_app) = state.ram_store.get(&app_id)
        && let Some(asset) = ram_app.entry_asset()
    {
        return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers).await;
    }
    let Some(installer) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let web_index = rec
        .manifest
        .entry
        .web_index
        .as_deref()
        .unwrap_or("ui/web/index.html");
    let asset = match installer.resolve_verified_asset_arc(&app_id, web_index) {
        Ok(asset) => asset,
        Err(err) => return map_installer_err_status(&err).into_response(),
    };
    render_fapp_html_response(&state, &rec, &asset, &query, &req_headers).await
}

/// Serves a cached cover thumbnail for a RAM-mounted or locally installed `.fapp` at
/// `/s/{token}/apps/{app_id}/cover` and `/s/{token}/fapp/{app_id}/cover`.
pub(super) async fn serve_fapp_cover(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id)): Path<(String, String)>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(ram_app) = state.ram_store.get(&app_id)
        && let Some(rel) = ram_app.cover_rel_path()
        && let Some(asset) = ram_app.resolve_or_fetch_asset(rel, &state.ram_store).await
    {
        let etag = format!("\"fapp-cover-{}\"", &asset.sha256[..asset.sha256.len().min(24)]);
        if if_none_match_matches(&req_headers, &etag) {
            return not_modified_response(&etag, IMMUTABLE_ASSET_CACHE_CONTROL);
        }
        return security_headers_bytes_response(
            StatusCode::OK,
            &asset.mime_type,
            asset.bytes,
            None,
            Some(&etag),
            Some(IMMUTABLE_ASSET_CACHE_CONTROL),
        );
    }

    let installer = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer));
    if let Some(inst) = installer
        && let Some(rec) = inst.get_installed_arc(&app_id)
    {
        let cover_rel = rec
            .manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref())
            .or(rec.manifest.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(rel) = cover_rel {
            if let Some(cached) = state.response_cache.get_cover(&app_id, &rec.package_sha256) {
                if if_none_match_matches(&req_headers, &cached.etag) {
                    return not_modified_response(&cached.etag, IMMUTABLE_ASSET_CACHE_CONTROL);
                }
                return security_headers_bytes_response(
                    StatusCode::OK,
                    &cached.mime_type,
                    cached.body,
                    None,
                    Some(&cached.etag),
                    Some(IMMUTABLE_ASSET_CACHE_CONTROL),
                );
            }
            if let Ok(asset) = resolve_fapp_asset_with_fallback(&inst, &rec, rel) {
                let etag = format!("\"fapp-cover-{}\"", &asset.sha256[..asset.sha256.len().min(24)]);
                let body = asset.to_shared_bytes();
                let mime = asset.mime_type.clone();
                state.response_cache.insert_cover(
                    app_id.clone(),
                    rec.package_sha256.clone(),
                    CachedLoopbackCover {
                        body: body.clone(),
                        mime_type: mime.clone(),
                        etag: etag.clone(),
                    },
                );
                if if_none_match_matches(&req_headers, &etag) {
                    return not_modified_response(&etag, IMMUTABLE_ASSET_CACHE_CONTROL);
                }
                return security_headers_bytes_response(
                    StatusCode::OK,
                    &mime,
                    body,
                    None,
                    Some(&etag),
                    Some(IMMUTABLE_ASSET_CACHE_CONTROL),
                );
            }
        }
    }

    StatusCode::NOT_FOUND.into_response()
}

pub(super) async fn serve_fapp_asset(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id, rel_path)): Path<(String, String, String)>,
    Query(query): Query<FappServeQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean_rel = rel_path.trim().trim_start_matches('/');

    if let Some(ram_app) = state.ram_store.get(&app_id) {
        if clean_rel.is_empty() {
            return match ram_app.entry_asset() {
                Some(asset) => {
                    render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers)
                        .await
                }
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
        let Some(asset) = ram_app.resolve_or_fetch_asset(clean_rel, &state.ram_store).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if asset.rel_path == ram_app.entry_rel_path || asset.mime_type.starts_with("text/html") {
            return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers)
                .await;
        }
        return serve_js_or_raw_asset(
            &state,
            &ram_app.app_id,
            "ram",
            &asset.rel_path,
            &asset.sha256,
            &asset.mime_type,
            asset.bytes,
            &req_headers,
        )
        .await;
    }

    let Some(installer) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if clean_rel.is_empty() {
        let web_index = rec
            .manifest
            .entry
            .web_index
            .as_deref()
            .unwrap_or("ui/web/index.html");
        return match installer.resolve_verified_asset_arc(&app_id, web_index) {
            Ok(asset) => {
                render_fapp_html_response(&state, &rec, &asset, &query, &req_headers).await
            }
            Err(err) => map_installer_err_status(&err).into_response(),
        };
    }

    let asset = match resolve_fapp_asset_with_fallback(&installer, &rec, clean_rel) {
        Ok(asset) => asset,
        Err(err) => return map_installer_err_status(&err).into_response(),
    };

    let web_index = rec
        .manifest
        .entry
        .web_index
        .as_deref()
        .unwrap_or("ui/web/index.html");
    if asset.rel_path == web_index || asset.mime_type.starts_with("text/html") {
        return render_fapp_html_response(&state, &rec, &asset, &query, &req_headers).await;
    }

    serve_js_or_raw_asset(
        &state,
        &rec.app_id,
        rec.active_slot.dir_name(),
        &asset.rel_path,
        &asset.sha256,
        &asset.mime_type,
        asset.to_shared_bytes(),
        &req_headers,
    )
    .await
}

pub(super) async fn handle_fapp_rpc(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id)): Path<(String, String)>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let payload = match body {
        Ok(Json(v)) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("invalid_json: {err}") })),
            )
                .into_response();
        }
    };
    let binding = state.fapp_host.read().as_ref().map(|h| {
        (
            Arc::clone(&h.installer),
            h.rpc_handler.as_ref().map(Arc::clone),
        )
    });
    let Some((installer, rpc_handler)) = binding else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "bridge_unavailable" })),
        )
            .into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "app_not_found" })),
        )
            .into_response();
    };
    if rec.status != InstalledAppStatus::Active {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "app_not_active" })),
        )
            .into_response();
    }
    let Some(handler) = rpc_handler else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "bridge_unavailable" })),
        )
            .into_response();
    };
    let result = (handler)(app_id, payload).await;
    (StatusCode::OK, Json(result)).into_response()
}

#[cfg(test)]
#[path = "fapp_serve_tests.rs"]
mod tests;
