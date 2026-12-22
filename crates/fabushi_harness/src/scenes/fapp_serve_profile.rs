//! Multi-file `.fapp` bundle AOT GPU profiling (`SP-F03`), asset fallback resolution,
//! cover thumbnail serving, and `fabushi.host.v1` JSON-RPC dispatch for [`super::fapp_serve`].

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::apps::installer::{
    FabushiAppInstaller, InstalledAppRecord, InstalledAppStatus, InstallerError, VerifiedAsset,
};

use super::fapp_cache::{
    CachedLoopbackCover, PreparedResponseCache, cached_immutable_asset_response,
};
use super::fapp_serve::{HtmlCapabilitySource, load_installed_asset_blocking};
use super::fapp_serve_helpers::{
    SceneRuntimeCapability, build_fapp_loopback_csp, detect_scene_runtime_capability,
    tour_hint_from_manifest,
};
use super::runtime_server::RuntimeServerState;
use super::scene_profiler::{
    MAX_MULTI_FILE_PROFILE_JS_FILES, MAX_MULTI_FILE_PROFILE_TOTAL_BYTES,
    MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES, ScenePerfProfile, is_profileable_bundle_js_asset,
    profile_scene_html, profile_scene_html_with_assets,
};

pub(super) fn map_installer_err_status(err: &InstallerError) -> StatusCode {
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

pub(super) fn resolve_fapp_asset_with_fallback(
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
                && !clean
                    .strip_prefix(parent)
                    .is_some_and(|rest| rest.starts_with('/'))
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

pub(super) fn resolve_html_source_meta(
    source: &HtmlCapabilitySource,
    raw_html: &str,
) -> (
    SceneRuntimeCapability,
    bool,
    Option<super::tour_bridge::SceneTourBridgeHint>,
    String,
) {
    match source {
        HtmlCapabilitySource::Installed { rec, .. } => {
            let cap = detect_scene_runtime_capability(raw_html, Some(&rec.manifest));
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
            let cap = ram_app.detect_capability(raw_html);
            let is_game =
                cap == SceneRuntimeCapability::KeyboardGame || ram_app.is_playable_game();
            (cap, is_game, ram_app.tour_hint(), ram_app.csp_header())
        }
    }
}

/// Returns `true` when preparing this HTML job will likely scan sibling `.js`/`.mjs` assets
/// (small `< 16 KiB` shell `index.html`, bundle profile cache miss, and sibling JS files exist)
/// so the HTTP handler offloads the scan onto `tokio::task::spawn_blocking`.
pub(super) fn source_may_need_multi_file_profile(
    source: &HtmlCapabilitySource,
    raw_len: usize,
    cache: &PreparedResponseCache,
) -> bool {
    if raw_len >= MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES {
        return false;
    }
    match source {
        HtmlCapabilitySource::Ram(ram_app) => {
            if !ram_app.is_archive_complete() {
                return false;
            }
            if !ram_app.package_sha256.trim().is_empty()
                && cache.get_bundle_profile(&ram_app.package_sha256).is_some()
            {
                return false;
            }
            ram_app
                .assets
                .read()
                .keys()
                .any(|rel| is_profileable_bundle_js_asset(rel))
        }
        HtmlCapabilitySource::Installed { rec, .. } => {
            if !rec.package_sha256.trim().is_empty()
                && cache.get_bundle_profile(&rec.package_sha256).is_some()
            {
                return false;
            }
            rec.file_hashes
                .keys()
                .any(|rel| is_profileable_bundle_js_asset(rel))
        }
    }
}

/// Resolves the authoritative [`ScenePerfProfile`] for a RAM-mounted or Installed `.fapp`.
///
/// When `raw_html.len() < 16 KiB`, aggregates sibling `.js`/`.mjs` assets (skipping bundled
/// `three.module*.js`/`three.core*.js`) and caches the resulting profile keyed by `package_sha256`
/// in [`PreparedResponseCache`]. Partial stream-only RAM mounts (`!is_archive_complete()`) are
/// never cached in `bundle_profiles` so a subsequent full-archive upgrade computes the true score.
pub(super) fn resolve_bundle_perf_profile(
    source: &HtmlCapabilitySource,
    raw_html: &str,
    cache: &PreparedResponseCache,
) -> ScenePerfProfile {
    if raw_html.len() >= MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES {
        return profile_scene_html(raw_html);
    }
    match source {
        HtmlCapabilitySource::Ram(ram_app) => {
            if !ram_app.is_archive_complete() {
                return profile_scene_html(raw_html);
            }
            let pkg_sha = ram_app.package_sha256.trim();
            if !pkg_sha.is_empty()
                && let Some(cached) = cache.get_bundle_profile(pkg_sha)
            {
                return cached;
            }
            let js_chunks: Vec<Bytes> = {
                let map = ram_app.assets.read();
                let mut paths: Vec<&String> = map
                    .keys()
                    .filter(|rel| is_profileable_bundle_js_asset(rel))
                    .collect();
                paths.sort();
                let mut remaining = MAX_MULTI_FILE_PROFILE_TOTAL_BYTES;
                let mut out = Vec::with_capacity(paths.len().min(MAX_MULTI_FILE_PROFILE_JS_FILES));
                for rel in paths.into_iter().take(MAX_MULTI_FILE_PROFILE_JS_FILES) {
                    if remaining == 0 {
                        break;
                    }
                    if let Some(asset) = map.get(rel) {
                        let take_len = asset.bytes.len().min(remaining);
                        remaining -= take_len;
                        out.push(asset.bytes.slice(..take_len));
                    }
                }
                out
            };
            let profile = profile_scene_html_with_assets(
                raw_html,
                js_chunks.iter().map(|b| b.as_ref()),
            );
            if !pkg_sha.is_empty() {
                cache.insert_bundle_profile(pkg_sha.to_string(), profile.clone());
            }
            profile
        }
        HtmlCapabilitySource::Installed { rec, installer } => {
            let pkg_sha = rec.package_sha256.trim();
            if !pkg_sha.is_empty()
                && let Some(cached) = cache.get_bundle_profile(pkg_sha)
            {
                return cached;
            }
            let mut paths: Vec<&String> = rec
                .file_hashes
                .keys()
                .filter(|rel| is_profileable_bundle_js_asset(rel))
                .collect();
            paths.sort();
            if paths.is_empty() {
                let profile = profile_scene_html(raw_html);
                if !pkg_sha.is_empty() {
                    cache.insert_bundle_profile(pkg_sha.to_string(), profile.clone());
                }
                return profile;
            }
            let mut remaining = MAX_MULTI_FILE_PROFILE_TOTAL_BYTES;
            let mut assets: Vec<(Arc<VerifiedAsset>, usize)> =
                Vec::with_capacity(paths.len().min(MAX_MULTI_FILE_PROFILE_JS_FILES));
            for rel in paths.into_iter().take(MAX_MULTI_FILE_PROFILE_JS_FILES) {
                if remaining == 0 {
                    break;
                }
                if let Ok(asset) = installer.resolve_verified_asset_arc(&rec.app_id, rel) {
                    let take_len = asset.bytes.len().min(remaining);
                    remaining -= take_len;
                    assets.push((asset, take_len));
                }
            }
            let profile = profile_scene_html_with_assets(
                raw_html,
                assets.iter().map(|(a, len)| &a.bytes[..*len]),
            );
            if !pkg_sha.is_empty() {
                cache.insert_bundle_profile(pkg_sha.to_string(), profile.clone());
            }
            profile
        }
    }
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
        state.ram_store.seed_poster_from_ram_app(&ram_app, None);
        let etag = format!("\"fapp-cover-{}\"", &asset.sha256[..asset.sha256.len().min(24)]);
        return cached_immutable_asset_response(asset.bytes, &asset.mime_type, &etag, &req_headers);
    }

    let installer = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer));
    if let Some(inst) = installer
        && let Some(rec) = inst.get_installed_arc(&app_id)
    {
        let is_game = rec.manifest.category.eq_ignore_ascii_case("game")
            || rec
                .manifest
                .interactive
                .as_ref()
                .is_some_and(|i| i.asset_kind.is_game());
        let cover_rel = rec
            .manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref())
            .or(rec.manifest.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(rel) = cover_rel {
            if let Some(cached) = state.response_cache.get_cover(&app_id, &rec.package_sha256) {
                if let Some(pc) = state.ram_store.poster_cache() {
                    super::ram_stream_hydrate::seed_poster_bytes_into_cache(
                        &pc,
                        &rec.app_id,
                        &rec.manifest.version,
                        is_game,
                        &cached.body,
                    );
                }
                return cached_immutable_asset_response(
                    cached.body,
                    &cached.mime_type,
                    &cached.etag,
                    &req_headers,
                );
            }
            if let Ok(asset) = load_installed_asset_blocking(inst, Arc::clone(&rec), rel, true).await
            {
                let etag = format!("\"fapp-cover-{}\"", &asset.sha256[..asset.sha256.len().min(24)]);
                let (body, mime) = (asset.to_shared_bytes(), asset.mime_type.clone());
                if let Some(pc) = state.ram_store.poster_cache() {
                    super::ram_stream_hydrate::seed_poster_bytes_into_cache(
                        &pc,
                        &rec.app_id,
                        &rec.manifest.version,
                        is_game,
                        &body,
                    );
                }
                state.response_cache.insert_cover(
                    app_id.clone(),
                    rec.package_sha256.clone(),
                    CachedLoopbackCover {
                        body: body.clone(),
                        mime_type: mime.clone(),
                        etag: etag.clone(),
                    },
                );
                return cached_immutable_asset_response(body, &mime, &etag, &req_headers);
            }
        }
    }
    StatusCode::NOT_FOUND.into_response()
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
