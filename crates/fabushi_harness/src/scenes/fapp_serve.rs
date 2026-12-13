//! Loopback multi-file `.fapp` asset, cover thumbnail, & JSON-RPC serving for
//! [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Serves SHA-256 verified offline `.fapp` bundles on `http://127.0.0.1:<port>/s/<token>/fapp/<app_id>/`
//! (and canonical `/apps/<app_id>/` aliases) with zero-copy `Bytes` LRU caching, `ETag`/`304`,
//! per-app Content-Security-Policy, fast-path `/ui/` & `/assets/` rewriting, offline Three.js r180
//! rewriting, and the unified Auto-Tour / Keyboard Takeover / Preload Self-Freeze bridge.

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
use super::runtime_html::{prepare_scene_html_with_options, rewrite_threejs_vendor_urls_cow};
use super::runtime_server::RuntimeServerState;
use super::tour_bridge::{SceneDprMode, SceneHostBridgeConfig, SceneTourBridgeHint};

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

struct HtmlRenderInput<'a> {
    app_id: &'a str,
    slug: &'a str,
    slot: &'static str,
    sha256: &'a str,
    raw_bytes: &'a [u8],
    interaction_mode: super::runtime_html::SceneInteractionMode,
    autoplay_tour: bool,
    tour_hint: Option<SceneTourBridgeHint>,
    is_playable_game: bool,
    capability: SceneRuntimeCapability,
    csp: String,
}

fn render_prepared_fapp_html(
    state: &RuntimeServerState,
    input: HtmlRenderInput<'_>,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let muted = parse_bool_query(query.muted.as_deref(), false);
    let preload = parse_bool_query(query.preload.as_deref(), false);
    let dpr = query
        .dpr
        .as_deref()
        .map(SceneDprMode::parse_str)
        .unwrap_or(SceneDprMode::Auto);

    let cache_key = PreparedHtmlCacheKey {
        app_or_slug: input.app_id.to_string(),
        slot: input.slot,
        sha256: input.sha256.to_string(),
        interaction: input.interaction_mode,
        autoplay_tour: input.autoplay_tour,
        muted,
        preload,
        dpr,
    };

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

    let raw_html = String::from_utf8_lossy(input.raw_bytes);
    let app_prefix = format!("/s/{}/fapp/{}", state.token, input.app_id);
    let rpc_url = format!("/s/{}/fapp-rpc/{}", state.token, input.app_id);
    let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
    let events_url = format!("/s/{}/events", state.token);

    let rewritten = rewrite_fapp_html_root_paths_cow(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);

    let prepared = prepare_scene_html_with_options(
        rewritten.as_ref(),
        &vendor_url,
        Some(&head_bridge),
        &SceneHostBridgeConfig {
            scene_slug: input.slug,
            events_url: &events_url,
            autoplay_tour: input.autoplay_tour,
            interaction_mode: input.interaction_mode,
            tour_hint: input.tour_hint,
            is_playable_game: input.is_playable_game,
            initial_muted: muted,
            preload,
            dpr_mode: dpr,
            capability: input.capability,
        },
    );
    let etag = format!(
        "\"fapp-html-{}-{}-{}-{}-{}-{}\"",
        &input.sha256[..input.sha256.len().min(16)],
        input.interaction_mode.as_str(),
        u8::from(input.autoplay_tour),
        u8::from(muted),
        u8::from(preload),
        dpr.as_str(),
    );
    let body = Bytes::from(prepared.into_bytes());
    state.response_cache.insert_html(
        cache_key,
        CachedPreparedHtml {
            body: body.clone(),
            etag: etag.clone(),
            csp: input.csp.clone(),
        },
    );

    if if_none_match_matches(req_headers, &etag) {
        return not_modified_response(&etag, HTML_CACHE_CONTROL);
    }
    security_headers_bytes_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        body,
        Some(&input.csp),
        Some(&etag),
        Some(HTML_CACHE_CONTROL),
    )
}

fn render_fapp_html_response(
    state: &RuntimeServerState,
    rec: &InstalledAppRecord,
    asset: &VerifiedAsset,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let raw_html = String::from_utf8_lossy(&asset.bytes);
    let capability = detect_scene_runtime_capability(&raw_html, Some(&rec.manifest));
    let (interaction_mode, autoplay_tour) = resolve_effective_fapp_playback(
        &rec.manifest,
        query.effective_interaction(),
        query.effective_autoplay(),
    );
    let is_playable_game = capability == SceneRuntimeCapability::KeyboardGame
        || rec
            .manifest
            .interactive
            .as_ref()
            .is_some_and(|i| i.asset_kind.is_game());
    render_prepared_fapp_html(
        state,
        HtmlRenderInput {
            app_id: &rec.app_id,
            slug: &rec.manifest.slug,
            slot: rec.active_slot.dir_name(),
            sha256: &asset.sha256,
            raw_bytes: &asset.bytes,
            interaction_mode,
            autoplay_tour,
            tour_hint: tour_hint_from_manifest(&rec.manifest),
            is_playable_game,
            capability,
            csp: build_fapp_loopback_csp(&rec.manifest),
        },
        query,
        req_headers,
    )
}

fn render_ram_app_html_response(
    state: &RuntimeServerState,
    ram_app: &RamMountedApp,
    asset: &RamMountedAsset,
    query: &FappServeQuery,
    req_headers: &HeaderMap,
) -> Response {
    let raw_html = String::from_utf8_lossy(&asset.bytes);
    let capability = ram_app.detect_capability(&raw_html);
    let (interaction_mode, autoplay_tour) = ram_app.resolve_playback(
        query.effective_interaction(),
        query.effective_autoplay(),
    );
    let is_playable_game =
        capability == SceneRuntimeCapability::KeyboardGame || ram_app.is_playable_game();
    render_prepared_fapp_html(
        state,
        HtmlRenderInput {
            app_id: &ram_app.app_id,
            slug: &ram_app.slug,
            slot: "ram",
            sha256: &asset.sha256,
            raw_bytes: &asset.bytes,
            interaction_mode,
            autoplay_tour,
            tour_hint: ram_app.tour_hint(),
            is_playable_game,
            capability,
            csp: ram_app.csp_header(),
        },
        query,
        req_headers,
    )
}

fn serve_js_or_raw_asset(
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
        } else if let Ok(js_str) = std::str::from_utf8(&raw_bytes)
            && (js_str.contains("three@") || js_str.contains("/api/v1/fabushi/scenes/vendor/"))
        {
            let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
            match rewrite_threejs_vendor_urls_cow(js_str, &vendor_url) {
                Cow::Owned(rewritten) => {
                    let b = Bytes::from(rewritten.into_bytes());
                    state.response_cache.insert_js(js_key, b.clone());
                    b
                }
                Cow::Borrowed(_) => raw_bytes,
            }
        } else {
            raw_bytes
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
        return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers);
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
    render_fapp_html_response(&state, &rec, &asset, &query, &req_headers)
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
                Some(asset) => render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers),
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
        let Some(asset) = ram_app.resolve_or_fetch_asset(clean_rel, &state.ram_store).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if asset.rel_path == ram_app.entry_rel_path || asset.mime_type.starts_with("text/html") {
            return render_ram_app_html_response(&state, &ram_app, &asset, &query, &req_headers);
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
        );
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
            Ok(asset) => render_fapp_html_response(&state, &rec, &asset, &query, &req_headers),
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
        return render_fapp_html_response(&state, &rec, &asset, &query, &req_headers);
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
mod tests {
    use super::*;
    use crate::apps::installer::InstallOptions;
    use crate::apps::interactive_spec::{CameraTourMode, CameraTourSpec, InteractiveAssetKind, InteractivePluginSpec};
    use crate::apps::manifest::{AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier, FabushiAppManifestV1};
    use crate::apps::package::{FappPackageBuilder, FappVerificationPolicy, generate_ed25519_keypair};
    use crate::scenes::{LocalSceneRuntimeServer, SceneInteractionMode};
    use tempfile::TempDir;

    #[test]
    fn rewrites_root_ui_and_assets_paths_for_fapp_html() {
        let html = r#"<html><head><link href="/assets/icon.svg"><link href="/other/x.css"></head><body><script src="/ui/web/app.js"></script><img src='/assets/earth_texture.jpg'></body></html>"#;
        let out = rewrite_fapp_html_root_paths(html, "/s/tok/fapp/com.fabushi.global-dharma");
        assert!(out.contains(r#"href="/s/tok/fapp/com.fabushi.global-dharma/assets/icon.svg""#));
        assert!(out.contains(r#"src="/s/tok/fapp/com.fabushi.global-dharma/ui/web/app.js""#));
        assert!(out.contains(r#"src='/s/tok/fapp/com.fabushi.global-dharma/assets/earth_texture.jpg'"#));
        assert!(out.contains(r#"href="/other/x.css""#));
        assert!(matches!(
            rewrite_fapp_html_root_paths_cow("<html><body>plain</body></html>", "/s/tok/fapp/x"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn builds_per_app_csp_with_worker_media_wasm_and_allow_hosts() {
        let mut manifest = FabushiAppManifestV1::default();
        manifest.network.allow_hosts = vec!["api.example.com".to_string(), "bad;host.evil".to_string()];
        manifest.network.allow_subdomains = true;
        let csp = build_fapp_loopback_csp(&manifest);
        assert!(csp.contains("worker-src 'self' blob: data:"));
        assert!(csp.contains("media-src 'self' blob: data:"));
        assert!(csp.contains("'wasm-unsafe-eval'"));
        assert!(csp.contains("'unsafe-inline'"));
        assert!(csp.contains("https://api.example.com"));
        assert!(csp.contains("https://*.api.example.com"));
        assert!(!csp.contains("bad;host.evil"));
    }

    #[test]
    fn pure_ui_plugin_defaults_to_explore_and_no_autoplay_tour() {
        let manifest = FabushiAppManifestV1::default();
        assert_eq!(
            resolve_effective_fapp_playback(&manifest, None, None),
            (SceneInteractionMode::Explore, false)
        );
        assert_eq!(
            resolve_effective_fapp_playback(&manifest, Some("explore"), Some("1")),
            (SceneInteractionMode::Explore, false)
        );
        let mut scene_manifest = FabushiAppManifestV1::default();
        scene_manifest.interactive = Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Scene3d,
            tour: Some(CameraTourSpec {
                supported: true,
                auto_play_on_feed: true,
                duration_secs: Some(100.0),
                loops: true,
                mode: CameraTourMode::DirectorApi,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(
            resolve_effective_fapp_playback(&scene_manifest, None, None),
            (SceneInteractionMode::Browse, true)
        );
        let hint = tour_hint_from_manifest(&scene_manifest).expect("tour hint");
        assert_eq!(hint.mode.as_deref(), Some("director_api"));
        assert_eq!(hint.duration_secs, Some(100.0));
    }

    #[tokio::test]
    async fn loopback_fapp_serving_caches_html_assets_cover_and_dispatches_rpc() {
        let tmp = TempDir::new().unwrap();
        let (sk, vk) = generate_ed25519_keypair().unwrap();
        let policy = FappVerificationPolicy::default().with_trusted_key("test-k1", vk);
        let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());

        let mut manifest = FabushiAppManifestV1::default();
        manifest.id = "io.fabushi.test.dharma-ui".to_string();
        manifest.slug = "dharma-ui".to_string();
        manifest.name = "Dharma Test".to_string();
        manifest.version = "1.0.0".to_string();
        manifest.author = AppAuthorSpec { name: "Fabushi".to_string(), ..Default::default() };
        manifest.trust_tier = AppTrustTier::Verified;
        manifest.platforms = vec![AppPlatform::Desktop];
        manifest.entry = AppEntrypointsSpec {
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            ..Default::default()
        };
        manifest.interactive = Some(InteractivePluginSpec {
            cover_asset: Some("assets/cover.jpg".to_string()),
            ..Default::default()
        });

        let mut builder = FappPackageBuilder::new(manifest).unwrap();
        builder.add_file("ui/web/index.html", br#"<!doctype html><html><head><link href="/assets/icon.svg"></head><body><script src="/ui/web/app.js"></script></body></html>"#.to_vec()).unwrap();
        builder.add_file("ui/web/app.js", b"console.log('dharma ready');".to_vec()).unwrap();
        builder.add_file("assets/icon.svg", b"<svg></svg>".to_vec()).unwrap();
        builder.add_file("assets/cover.jpg", b"\xFF\xD8\xFF\xE0TESTJPG".to_vec()).unwrap();
        let bytes = builder.build_signed(&sk, "test-k1").unwrap();
        installer.install_from_bytes(&bytes, &policy, &InstallOptions::default()).unwrap();

        let srv = LocalSceneRuntimeServer::start().await.unwrap();
        let client = reqwest::Client::new();
        let entry_url = srv.fapp_entry_url("io.fabushi.test.dharma-ui", SceneInteractionMode::Explore, false);

        assert_eq!(client.get(&entry_url).send().await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
        srv.set_fapp_host(Arc::clone(&installer), None);

        let resp = client.get(&entry_url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        let html = resp.text().await.unwrap();
        assert!(html.contains("window.__FABUSHI_ASSET_URL__"));
        assert!(html.contains("/fapp/io.fabushi.test.dharma-ui/ui/web/app.js"));
        // 304 on ETag hit
        let resp304 = client.get(&entry_url).header(reqwest::header::IF_NONE_MATCH, &etag).send().await.unwrap();
        assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

        // Cover route serves cached cover image
        let cover_resp = client.get(srv.fapp_cover_url("io.fabushi.test.dharma-ui")).send().await.unwrap();
        assert_eq!(cover_resp.status(), StatusCode::OK);
        assert_eq!(cover_resp.bytes().await.unwrap().as_ref(), b"\xFF\xD8\xFF\xE0TESTJPG");

        let base_app = entry_url.split("/?").next().unwrap();
        assert_eq!(client.get(format!("{base_app}/ui/web/app.js")).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(client.get(format!("{base_app}/app.js")).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(client.get(format!("{base_app}/assets/icon.svg")).send().await.unwrap().status(), StatusCode::OK);

        let rpc_url = base_app.replace("/fapp/", "/fapp-rpc/");
        let handler: FappRpcHandler = Arc::new(|app_id, req| {
            Box::pin(async move { json!({ "ok": true, "appId": app_id, "echo": req["method"] }) })
        });
        srv.set_fapp_host(installer, Some(handler));
        let ok_resp: Value = client.post(&rpc_url).json(&json!({"method":"host.getCapabilities"})).send().await.unwrap().json().await.unwrap();
        assert_eq!(ok_resp["ok"], json!(true));
        assert_eq!(ok_resp["appId"], json!("io.fabushi.test.dharma-ui"));
    }
}
