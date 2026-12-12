//! Loopback multi-file `.fapp` asset & JSON-RPC serving for [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Serves SHA-256 verified offline `.fapp` bundles (UI plugins such as `com.fabushi.global-dharma`,
//! 3D worlds, 3D/2D games, and interactive animations) on `http://127.0.0.1:<port>/s/<token>/fapp/<app_id>/`
//! with per-app Content-Security-Policy, automatic `/ui/` & `/assets/` path rewriting,
//! `window.__FABUSHI_ASSET_URL__`, `window.__FABUSHI_HOST_BRIDGE__` (`POST /s/<token>/fapp-rpc/<app_id>`),
//! offline Three.js r180 + addons rewriting, and the unified Auto-Tour & Interactive Takeover bridge.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::apps::installer::{FabushiAppInstaller, InstalledAppRecord, InstalledAppStatus, InstallerError, VerifiedAsset};
use crate::apps::interactive_spec::{CameraTourMode, InteractiveAssetKind};
use crate::apps::manifest::FabushiAppManifestV1;

use super::runtime_html::{
    SceneInteractionMode, prepare_scene_html_with_options, rewrite_threejs_vendor_urls,
};
use super::runtime_server::{RuntimeServerState, security_headers_response_owned};
use super::tour_bridge::{SceneHostBridgeConfig, SceneTourBridgeHint};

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
    pub autoplay_tour: Option<String>,
}

fn is_safe_csp_host(host: &str) -> bool {
    !host.is_empty()
        && !host.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\'' | b'"' | b'*' | b'\\' | b'/')
        })
}

/// Builds a per-app loopback Content-Security-Policy header allowing `'self'`, `'wasm-unsafe-eval'`,
/// `'unsafe-inline'`, `blob:`, `data:`, `worker-src 'self' blob: data:`, `media-src 'self' blob: data:`,
/// and strictly validated `manifest.network.allow_hosts` entries in `connect-src` / `img-src`.
pub fn build_fapp_loopback_csp(manifest: &FabushiAppManifestV1) -> String {
    let mut connect_sources = vec!["'self'".to_string(), "data:".to_string(), "blob:".to_string()];
    let mut img_sources = vec!["'self'".to_string(), "data:".to_string(), "blob:".to_string()];

    for raw_host in &manifest.network.allow_hosts {
        let clean = raw_host.trim().to_ascii_lowercase();
        if !is_safe_csp_host(&clean) {
            continue;
        }
        if manifest.network.allow_localhost && (clean == "localhost" || clean == "127.0.0.1") {
            let http_origin = format!("http://{clean}");
            if !connect_sources.contains(&http_origin) {
                connect_sources.push(http_origin.clone());
            }
            if !img_sources.contains(&http_origin) {
                img_sources.push(http_origin);
            }
        }
        let https_origin = format!("https://{clean}");
        if !connect_sources.contains(&https_origin) {
            connect_sources.push(https_origin.clone());
        }
        if !img_sources.contains(&https_origin) {
            img_sources.push(https_origin);
        }
        if manifest.network.allow_subdomains {
            let sub_origin = format!("https://*.{clean}");
            if !connect_sources.contains(&sub_origin) {
                connect_sources.push(sub_origin.clone());
            }
            if !img_sources.contains(&sub_origin) {
                img_sources.push(sub_origin);
            }
        }
    }

    format!(
        "default-src 'self' data: blob:; \
         script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline' blob: data:; \
         style-src 'self' 'unsafe-inline' data: blob:; \
         img-src {}; \
         font-src 'self' data: blob:; \
         media-src 'self' blob: data:; \
         worker-src 'self' blob: data:; \
         connect-src {}; \
         object-src 'none'; base-uri 'self'; frame-ancestors 'none'",
        img_sources.join(" "),
        connect_sources.join(" "),
    )
}

/// Rewrites leading-slash `/ui/` and `/assets/` paths inside HTML `src="..."`/`href="..."`
/// attributes (both double and single quotes) to `{app_prefix}/ui/` and `{app_prefix}/assets/`.
pub fn rewrite_fapp_html_root_paths(html: &str, app_prefix: &str) -> String {
    let prefix = app_prefix.trim_end_matches('/');
    if prefix.is_empty() {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 64);
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &html[i..];
        let attr_len = if bytes[i..].len() >= 4
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && bytes[i..i + 3].eq_ignore_ascii_case(b"src")
        {
            Some(3)
        } else if bytes[i..].len() >= 5
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && bytes[i..i + 4].eq_ignore_ascii_case(b"href")
        {
            Some(4)
        } else {
            None
        };

        if let Some(alen) = attr_len {
            let mut pos = i + alen;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == b'=' {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                    let after_quote = &html[pos + 1..];
                    if after_quote.starts_with("/ui/") || after_quote.starts_with("/assets/") {
                        out.push_str(&html[i..=pos]);
                        out.push_str(prefix);
                        i = pos + 1;
                        continue;
                    }
                }
            }
        }

        let ch = rest.chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn to_js_string_literal(raw: &str) -> String {
    serde_json::to_string(raw)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace("</", "<\\/")
}

/// Builds the `<head>` bootstrap script injecting `window.__FABUSHI_ASSET_URL__` and
/// `window.__FABUSHI_HOST_BRIDGE__` (`fabushi.host.v1` JSON-RPC over loopback HTTP).
pub fn build_fapp_head_bridge_script(app_prefix: &str, rpc_url: &str) -> String {
    let base_with_slash = format!("{}/", app_prefix.trim_end_matches('/'));
    let base_lit = to_js_string_literal(&base_with_slash);
    let rpc_lit = to_js_string_literal(rpc_url);
    format!(
        r#"<script>
window.__FABUSHI_ASSET_URL__ = function(rel) {{
  return {base_lit} + String(rel || '').replace(/^\/+/, '');
}};
window.__FABUSHI_HOST_BRIDGE__ = function(req) {{
  return fetch({rpc_lit}, {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify(req)
  }}).then(function(r) {{ return r.json(); }});
}};
</script>"#
    )
}

/// Converts a `.fapp` manifest's `interactive.tour` metadata into a [`SceneTourBridgeHint`].
/// Pure `UiPlugin` apps without a declared tour explicitly disable tour auto-detection.
pub fn tour_hint_from_manifest(manifest: &FabushiAppManifestV1) -> Option<SceneTourBridgeHint> {
    let Some(interactive) = &manifest.interactive else {
        return Some(SceneTourBridgeHint {
            supported: Some(false),
            auto_play_on_feed: Some(false),
            mode: Some("none".to_string()),
            ..Default::default()
        });
    };
    if let Some(tour) = &interactive.tour {
        return Some(SceneTourBridgeHint {
            supported: Some(tour.supported),
            auto_play_on_feed: Some(tour.auto_play_on_feed),
            duration_secs: tour.duration_secs,
            loops: Some(tour.loops),
            mode: Some(tour.mode.as_str().to_string()),
            hotkey: tour.hotkey.clone(),
            trigger_selector: tour.trigger_selector.clone(),
            pause_selector: tour.pause_selector.clone(),
            stops_on_user_input: Some(tour.stops_on_user_input),
        });
    }
    if interactive.asset_kind == InteractiveAssetKind::UiPlugin {
        return Some(SceneTourBridgeHint {
            supported: Some(false),
            auto_play_on_feed: Some(false),
            mode: Some("none".to_string()),
            ..Default::default()
        });
    }
    None
}

/// Computes the effective `(SceneInteractionMode, autoplay_tour)` for a `.fapp` HTML entrypoint.
/// Pure `UiPlugin` apps (such as `com.fabushi.global-dharma`) default `autoplay_tour` to `false`
/// and enter `Explore` (interactive) mode cleanly unless overridden.
pub fn resolve_effective_fapp_playback(
    manifest: &FabushiAppManifestV1,
    query_interaction: Option<&str>,
    query_autoplay_tour: Option<&str>,
) -> (SceneInteractionMode, bool) {
    let declared_tour = manifest
        .interactive
        .as_ref()
        .and_then(|spec| spec.tour.as_ref());
    let tour_supported =
        declared_tour.is_some_and(|t| t.supported && t.mode != CameraTourMode::None);
    let is_pure_ui_plugin = manifest.interactive.as_ref().is_none_or(|spec| {
        spec.asset_kind == InteractiveAssetKind::UiPlugin && !tour_supported
    });

    let tour_explicitly_disabled =
        declared_tour.is_some_and(|t| !t.supported || t.mode == CameraTourMode::None);
    let autoplay_tour = if is_pure_ui_plugin || tour_explicitly_disabled {
        false
    } else if let Some(raw) = query_autoplay_tour {
        raw != "0" && !raw.eq_ignore_ascii_case("false")
    } else if let Some(tour) = declared_tour {
        tour.supported && tour.auto_play_on_feed
    } else {
        true
    };

    let interaction_mode = if let Some(raw) = query_interaction {
        SceneInteractionMode::parse_str(raw)
    } else if is_pure_ui_plugin || !autoplay_tour {
        SceneInteractionMode::Explore
    } else {
        SceneInteractionMode::Browse
    };

    (interaction_mode, autoplay_tour)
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

fn render_fapp_html_response(
    state: &RuntimeServerState,
    rec: &InstalledAppRecord,
    raw_bytes: &[u8],
    query: &FappServeQuery,
) -> Response {
    let raw_html = String::from_utf8_lossy(raw_bytes);
    let app_prefix = format!("/s/{}/fapp/{}", state.token, rec.app_id);
    let rpc_url = format!("/s/{}/fapp-rpc/{}", state.token, rec.app_id);
    let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
    let events_url = format!("/s/{}/events", state.token);

    let rewritten = rewrite_fapp_html_root_paths(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);
    let tour_hint = tour_hint_from_manifest(&rec.manifest);
    let (interaction_mode, autoplay_tour) = resolve_effective_fapp_playback(
        &rec.manifest,
        query.interaction.as_deref(),
        query.autoplay_tour.as_deref(),
    );

    let prepared = prepare_scene_html_with_options(
        &rewritten,
        &vendor_url,
        Some(&head_bridge),
        &SceneHostBridgeConfig {
            scene_slug: &rec.manifest.slug,
            events_url: &events_url,
            autoplay_tour,
            interaction_mode,
            tour_hint,
        },
    );
    let csp = build_fapp_loopback_csp(&rec.manifest);
    security_headers_response_owned(
        StatusCode::OK,
        "text/html; charset=utf-8",
        prepared.into_bytes(),
        Some(csp),
    )
}

pub(super) async fn serve_fapp_index(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id)): Path<(String, String)>,
    Query(query): Query<FappServeQuery>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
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
    render_fapp_html_response(&state, &rec, &asset.bytes, &query)
}

pub(super) async fn serve_fapp_asset(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, app_id, rel_path)): Path<(String, String, String)>,
    Query(query): Query<FappServeQuery>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(installer) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(rec) = installer.get_installed_arc(&app_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let clean_rel = rel_path.trim().trim_start_matches('/');
    if clean_rel.is_empty() {
        let web_index = rec
            .manifest
            .entry
            .web_index
            .as_deref()
            .unwrap_or("ui/web/index.html");
        return match installer.resolve_verified_asset_arc(&app_id, web_index) {
            Ok(asset) => render_fapp_html_response(&state, &rec, &asset.bytes, &query),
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
        return render_fapp_html_response(&state, &rec, &asset.bytes, &query);
    }

    let body_bytes = if (asset.rel_path.ends_with(".js") || asset.rel_path.ends_with(".mjs"))
        && let Ok(js_str) = std::str::from_utf8(&asset.bytes)
        && js_str.contains("three@")
    {
        let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
        rewrite_threejs_vendor_urls(js_str, &vendor_url).into_bytes()
    } else {
        asset.bytes.clone()
    };

    let mut resp = security_headers_response_owned(
        StatusCode::OK,
        &asset.mime_type,
        body_bytes,
        None,
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    resp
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
    use crate::apps::interactive_spec::{CameraTourSpec, InteractivePluginSpec};
    use crate::apps::manifest::{AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier};
    use crate::apps::package::{FappPackageBuilder, FappVerificationPolicy, generate_ed25519_keypair};
    use crate::scenes::LocalSceneRuntimeServer;
    use tempfile::TempDir;

    #[test]
    fn rewrites_root_ui_and_assets_paths_for_fapp_html() {
        let html = r#"<html><head><link href="/assets/icon.svg"><link href="/other/x.css"></head><body><script src="/ui/web/app.js"></script><img src='/assets/earth_texture.jpg'></body></html>"#;
        let out = rewrite_fapp_html_root_paths(html, "/s/tok/fapp/com.fabushi.global-dharma");
        assert!(out.contains(r#"href="/s/tok/fapp/com.fabushi.global-dharma/assets/icon.svg""#));
        assert!(out.contains(r#"src="/s/tok/fapp/com.fabushi.global-dharma/ui/web/app.js""#));
        assert!(out.contains(r#"src='/s/tok/fapp/com.fabushi.global-dharma/assets/earth_texture.jpg'"#));
        assert!(out.contains(r#"href="/other/x.css""#));
    }

    #[test]
    fn builds_per_app_csp_with_worker_media_wasm_and_allow_hosts() {
        let mut manifest = FabushiAppManifestV1::default();
        manifest.network.allow_hosts = vec![
            "api.example.com".to_string(),
            "bad;host.evil".to_string(),
        ];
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
    async fn loopback_fapp_serving_rewrites_assets_and_dispatches_rpc() {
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

        let mut builder = FappPackageBuilder::new(manifest).unwrap();
        builder
            .add_file(
                "ui/web/index.html",
                br#"<!doctype html><html><head><link href="/assets/icon.svg"></head><body><script src="/ui/web/app.js"></script></body></html>"#.to_vec(),
            )
            .unwrap();
        builder
            .add_file("ui/web/app.js", b"console.log('dharma ready');".to_vec())
            .unwrap();
        builder
            .add_file("assets/icon.svg", b"<svg></svg>".to_vec())
            .unwrap();
        let bytes = builder.build_signed(&sk, "test-k1").unwrap();
        installer
            .install_from_bytes(&bytes, &policy, &InstallOptions::default())
            .unwrap();

        let srv = LocalSceneRuntimeServer::start().await.unwrap();
        let client = reqwest::Client::new();
        let entry_url = srv.fapp_entry_url("io.fabushi.test.dharma-ui", SceneInteractionMode::Explore, false);

        // Before binding fapp_host, returns 503.
        assert_eq!(client.get(&entry_url).send().await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);

        // Bind installer with no RPC handler first -> HTML serves, RPC returns bridge_unavailable.
        srv.set_fapp_host(Arc::clone(&installer), None);
        let resp = client.get(&entry_url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let csp = resp.headers().get(reqwest::header::CONTENT_SECURITY_POLICY).unwrap().to_str().unwrap().to_string();
        assert!(csp.contains("worker-src 'self' blob: data:"));
        let html = resp.text().await.unwrap();
        assert!(html.contains("window.__FABUSHI_ASSET_URL__"));
        assert!(html.contains("window.__FABUSHI_HOST_BRIDGE__"));
        assert!(html.contains("/fapp/io.fabushi.test.dharma-ui/ui/web/app.js"));
        assert!(html.contains("/fapp/io.fabushi.test.dharma-ui/assets/icon.svg"));

        let base_app = entry_url.split("/?").next().unwrap();
        // Direct asset & ui/web/ fallback both serve 200.
        assert_eq!(client.get(format!("{base_app}/ui/web/app.js")).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(client.get(format!("{base_app}/app.js")).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(client.get(format!("{base_app}/assets/icon.svg")).send().await.unwrap().status(), StatusCode::OK);

        let rpc_url = base_app.replace("/fapp/", "/fapp-rpc/");
        let unavail: Value = client.post(&rpc_url).json(&json!({"method":"host.getCapabilities"})).send().await.unwrap().json().await.unwrap();
        assert_eq!(unavail["ok"], json!(false));
        assert_eq!(unavail["error"], json!("bridge_unavailable"));

        // Bind live RPC handler -> invokes and returns structured JSON.
        let handler: FappRpcHandler = Arc::new(|app_id, req| {
            Box::pin(async move { json!({ "ok": true, "appId": app_id, "echo": req["method"] }) })
        });
        srv.set_fapp_host(installer, Some(handler));
        let ok_resp: Value = client.post(&rpc_url).json(&json!({"method":"host.getCapabilities"})).send().await.unwrap().json().await.unwrap();
        assert_eq!(ok_resp["ok"], json!(true));
        assert_eq!(ok_resp["appId"], json!("io.fabushi.test.dharma-ui"));
        assert_eq!(ok_resp["echo"], json!("host.getCapabilities"));
    }
}

