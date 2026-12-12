//! Sandboxed loopback runtime server (`127.0.0.1:0`) for live interactive Fabushi Code Scenes
//! and multi-file `.fapp` plugins.
//!
//! Serves registered user/Bot-published HTML/JS/WebGL2/Three.js scenes and verified offline `.fapp`
//! bundles on an ephemeral localhost port protected by a 128-bit random capability token path
//! (`/s/<token>/...`), along with the complete bundled offline Three.js r180 ES module pair +
//! 27 `examples/jsm/*` addons, `fabushi.host.v1` JSON-RPC loopback dispatch, and reactive bridge
//! event streaming over `tokio::sync::broadcast`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

use crate::apps::installer::FabushiAppInstaller;

use super::fapp_serve::{
    FappHostBinding, FappRpcHandler, handle_fapp_rpc, serve_fapp_asset, serve_fapp_index,
};
use super::runtime_html::{
    SceneInteractionMode, prepare_scene_html_for_runtime, render_video_stage_html,
};
use super::vendor::resolve_vendor_three_asset;

/// Content-Security-Policy for sandboxed loopback scene HTML documents.
///
/// Permits loopback `'self'` (local Three.js vendor modules + addons, `/events` bridge, video proxy),
/// `blob:`/`data:` (WebWorkers, procedural textures, WebAudio), inline scripts/styles and
/// `'wasm-unsafe-eval'` for single-file scenes, and public `https:` CDN assets while blocking
/// plugins (`object-src 'none'`), framing (`frame-ancestors 'none'`), and cleartext LAN hosts.
const SCENE_HTML_CSP: &str = "default-src 'self' https: data: blob:; \
    script-src 'self' https: 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' blob: data:; \
    style-src 'self' https: 'unsafe-inline' data: blob:; \
    img-src 'self' https: data: blob:; \
    media-src 'self' https: data: blob:; \
    font-src 'self' https: data: blob:; \
    connect-src 'self' https: data: blob:; \
    worker-src 'self' blob: data:; \
    object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

/// Dynamic scene bundle registered into the local loopback runtime (fetched from the server or
/// freshly published by a user/Bot).
#[derive(Debug, Clone)]
pub struct DynamicSceneRegistration {
    pub slug: String,
    pub title: String,
    pub html_bundle: String,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
}

/// Typed event pushed from an active live code scene or `.fapp` back to the Desktop host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneBridgeEventKind {
    SwipeNext,
    SwipePrev,
    Ready,
    ModeChanged,
    Error,
    TourStateChanged,
    InteractionAutoTakeover,
}

impl SceneBridgeEventKind {
    fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "swipe_next" => Some(Self::SwipeNext),
            "swipe_prev" => Some(Self::SwipePrev),
            "ready" => Some(Self::Ready),
            "mode_changed" => Some(Self::ModeChanged),
            "error" => Some(Self::Error),
            "tour_state_changed" => Some(Self::TourStateChanged),
            "interaction_auto_takeover" => Some(Self::InteractionAutoTakeover),
            _ => None,
        }
    }
}

/// Reactive event emitted by the loopback scene runtime server.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneBridgeEvent {
    pub slug: String,
    pub kind: SceneBridgeEventKind,
    pub detail: String,
    /// Populated on `SceneBridgeEventKind::TourStateChanged`: whether a guided tour is supported.
    pub tour_supported: Option<bool>,
    /// Populated on `SceneBridgeEventKind::TourStateChanged`: `"playing" | "paused" | "interactive" | "none"`.
    pub tour_state: Option<String>,
    /// Populated on `SceneBridgeEventKind::TourStateChanged` when elapsed tour time is known.
    pub tour_elapsed_secs: Option<f32>,
    /// Populated on `SceneBridgeEventKind::TourStateChanged` when total tour duration is known.
    pub tour_duration_secs: Option<f32>,
}

impl SceneBridgeEvent {
    /// Returns the takeover reason when `kind == SceneBridgeEventKind::InteractionAutoTakeover`.
    pub fn takeover_reason(&self) -> Option<&str> {
        (self.kind == SceneBridgeEventKind::InteractionAutoTakeover).then_some(self.detail.as_str())
    }
}

#[derive(Debug, Deserialize)]
struct SceneServeQuery {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    autoplay: Option<String>,
    #[serde(default)]
    interaction: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IncomingBridgeEvent {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    supported: Option<bool>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    elapsed_secs: Option<f32>,
    #[serde(default)]
    duration_secs: Option<f32>,
}

pub(super) struct RuntimeServerState {
    pub(super) token: String,
    pub(super) dynamic_scenes: RwLock<HashMap<String, DynamicSceneRegistration>>,
    pub(super) fapp_host: RwLock<Option<FappHostBinding>>,
    pub(super) events_tx: broadcast::Sender<SceneBridgeEvent>,
    pub(super) http_client: reqwest::Client,
}

impl RuntimeServerState {
    pub(super) fn verify_token(&self, candidate: &str) -> bool {
        let expected = self.token.as_bytes();
        let actual = candidate.as_bytes();
        expected.len() == actual.len() && bool::from(expected.ct_eq(actual))
    }
}

/// Process-local loopback HTTP server powering live WebGL2/WebGPU/Three.js/Canvas/HTML code
/// scenes and verified multi-file `.fapp` UI plugins & 3D assets.
pub struct LocalSceneRuntimeServer {
    addr: SocketAddr,
    token: String,
    state: Arc<RuntimeServerState>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl LocalSceneRuntimeServer {
    /// Starts an isolated loopback runtime server on `127.0.0.1:0` using the current Tokio runtime.
    pub async fn start() -> Result<Self, String> {
        let mut raw_token = [0u8; 16];
        getrandom::getrandom(&mut raw_token)
            .map_err(|e| format!("failed to generate scene runtime capability token: {e}"))?;
        let token = hex::encode(raw_token);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("failed to bind loopback scene runtime listener: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read loopback scene runtime addr: {e}"))?;

        let http_client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .dns_resolver(Arc::new(crate::security::http_client::SafePublicDnsResolver))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("too many redirects");
                }
                if !browser_policy::is_public_http_url(attempt.url().as_str()) {
                    return attempt.error("blocked non-public redirect target");
                }
                attempt.follow()
            }))
            .build()
            .map_err(|e| format!("failed to build scene video proxy HTTP client: {e}"))?;

        let (events_tx, _) = broadcast::channel(64);
        let state = Arc::new(RuntimeServerState {
            token: token.clone(),
            dynamic_scenes: RwLock::new(HashMap::new()),
            fapp_host: RwLock::new(None),
            events_tx,
            http_client,
        });

        let app = Router::new()
            .route(
                "/s/{token}/vendor/three@0.180.0/{*path}",
                get(serve_three_vendor_file),
            )
            .route("/s/{token}/video/{slug}", get(serve_video_stream))
            .route("/s/{token}/scene/{slug}", get(serve_scene))
            .route("/s/{token}/fapp/{app_id}", get(serve_fapp_index))
            .route("/s/{token}/fapp/{app_id}/", get(serve_fapp_index))
            .route("/s/{token}/fapp/{app_id}/{*rel_path}", get(serve_fapp_asset))
            .route(
                "/s/{token}/fapp-rpc/{app_id}",
                post(handle_fapp_rpc).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
            )
            .route(
                "/s/{token}/events",
                post(ingest_bridge_event).layer(DefaultBodyLimit::max(8 * 1024)),
            )
            .with_state(Arc::clone(&state));

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Ok(Self {
            addr,
            token,
            state,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    /// Binds a verified `.fapp` installer and optional `fabushi.host.v1` JSON-RPC handler so
    /// installed `.fapp` UI plugins & 3D assets can be served directly over loopback HTTP.
    pub fn set_fapp_host(
        &self,
        installer: Arc<FabushiAppInstaller>,
        rpc_handler: Option<FappRpcHandler>,
    ) {
        *self.state.fapp_host.write() = Some(FappHostBinding {
            installer,
            rpc_handler,
        });
    }

    /// Returns the local `http://127.0.0.1:<port>` origin.
    pub fn base_origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Returns the capability-scoped URL for the bundled Three.js r180 ES module.
    pub fn vendor_three_module_url(&self) -> String {
        format!(
            "http://{}/s/{}/vendor/three@0.180.0/three.module.js",
            self.addr, self.token
        )
    }

    /// Returns the capability-scoped URL for the bundled Three.js r180 core companion.
    pub fn vendor_three_core_url(&self) -> String {
        format!(
            "http://{}/s/{}/vendor/three@0.180.0/three.core.min.js",
            self.addr, self.token
        )
    }

    /// Returns the capability-scoped base URL for bundled Three.js r180 `examples/jsm/*` addons.
    pub fn vendor_three_addons_base_url(&self) -> String {
        format!(
            "http://{}/s/{}/vendor/three@0.180.0/examples/jsm/",
            self.addr, self.token
        )
    }

    /// Returns the capability-scoped loopback URL for launching an installed `.fapp` entrypoint.
    pub fn fapp_entry_url(
        &self,
        app_id: &str,
        mode: SceneInteractionMode,
        autoplay_tour: bool,
    ) -> String {
        let clean_app_id = app_id.trim();
        let auto = if autoplay_tour { "1" } else { "0" };
        format!(
            "http://{}/s/{}/fapp/{}/?interaction={}&autoplay_tour={auto}",
            self.addr,
            self.token,
            clean_app_id,
            mode.as_str()
        )
    }

    /// Returns the capability-scoped URL for rendering a registered scene in `code` or `video` mode.
    pub fn scene_url(
        &self,
        slug: &str,
        video_mode: bool,
        autoplay: bool,
        interaction: SceneInteractionMode,
    ) -> String {
        let clean_slug = slug.trim();
        let mode = if video_mode { "video" } else { "code" };
        let auto = if autoplay { "1" } else { "0" };
        format!(
            "http://{}/s/{}/scene/{}?mode={mode}&autoplay={auto}&interaction={}",
            self.addr,
            self.token,
            clean_slug,
            interaction.as_str()
        )
    }

    /// Registers or updates a dynamic (server-fetched or freshly published) HTML scene bundle.
    pub fn register_dynamic_scene(&self, entry: DynamicSceneRegistration) {
        let key = entry.slug.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        self.state.dynamic_scenes.write().insert(key, entry);
    }

    /// Returns `true` when `slug` is currently registered and ready to serve from this runtime.
    pub fn has_dynamic_scene(&self, slug: &str) -> bool {
        let key = slug.trim().to_ascii_lowercase();
        !key.is_empty() && self.state.dynamic_scenes.read().contains_key(&key)
    }

    /// Removes a previously registered scene by slug, returning `true` if one was present.
    pub fn unregister_dynamic_scene(&self, slug: &str) -> bool {
        let key = slug.trim().to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        self.state.dynamic_scenes.write().remove(&key).is_some()
    }

    /// Subscribes to live gesture, tour, takeover, readiness, and error diagnostic events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<SceneBridgeEvent> {
        self.state.events_tx.subscribe()
    }
}

impl Drop for LocalSceneRuntimeServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) fn security_headers_response_owned(
    status: StatusCode,
    content_type: &str,
    body: Vec<u8>,
    csp: Option<String>,
) -> Response {
    let mut resp = (status, body).into_response();
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if let Some(policy) = csp
        && let Ok(val) = HeaderValue::from_str(&policy)
    {
        headers.insert(header::CONTENT_SECURITY_POLICY, val);
    }
    resp
}

fn security_headers_response(
    status: StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
    csp: Option<&'static str>,
) -> Response {
    security_headers_response_owned(status, content_type, body, csp.map(str::to_string))
}

async fn serve_three_vendor_file(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, file)): Path<(String, String)>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(bytes) = resolve_vendor_three_asset(&file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp = security_headers_response(
        StatusCode::OK,
        "text/javascript; charset=utf-8",
        bytes.to_vec(),
        None,
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    resp
}

async fn serve_video_stream(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
    method: axum::http::Method,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let slug_key = slug.trim().to_ascii_lowercase();
    let upstream_url = state
        .dynamic_scenes
        .read()
        .get(&slug_key)
        .and_then(|s| s.video_url.clone());
    let Some(video_url) = upstream_url else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !browser_policy::is_public_http_url(&video_url) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let reqwest_method = if method == axum::http::Method::HEAD {
        reqwest::Method::HEAD
    } else {
        reqwest::Method::GET
    };
    let mut req = state.http_client.request(reqwest_method, &video_url);
    if let Some(range) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        req = req.header(reqwest::header::RANGE, range);
    }

    let upstream = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("video upstream unavailable: {err}"),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|ct| ct.to_ascii_lowercase().starts_with("video/"))
        .and_then(|ct| HeaderValue::from_str(ct).ok())
        .unwrap_or_else(|| HeaderValue::from_static("video/mp4"));

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"))
        .header(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"))
        .header(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"))
        .header(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));

    for hdr in [
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(val) = upstream
            .headers()
            .get(hdr.as_str())
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok())
        {
            builder = builder.header(hdr, val);
        }
    }

    let body = if method == axum::http::Method::HEAD || !status.is_success() {
        Body::empty()
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_scene(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
    Query(query): Query<SceneServeQuery>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let video_mode = query
        .mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("video"));
    let autoplay = query
        .autoplay
        .as_deref()
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("false"));
    let interaction = query
        .interaction
        .as_deref()
        .map(SceneInteractionMode::parse_str)
        .unwrap_or(SceneInteractionMode::Browse);

    let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);
    let events_url = format!("/s/{}/events", state.token);

    let Some(dyn_scene) = state
        .dynamic_scenes
        .read()
        .get(&slug.trim().to_ascii_lowercase())
        .cloned()
    else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if video_mode && dyn_scene.video_url.is_some() {
        let proxy_video_url = format!("/s/{}/video/{}", state.token, dyn_scene.slug);
        let html = render_video_stage_html(
            &proxy_video_url,
            dyn_scene.cover_image_url.as_deref(),
            &dyn_scene.title,
            &events_url,
            &dyn_scene.slug,
        );
        return security_headers_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            html.into_bytes(),
            Some(SCENE_HTML_CSP),
        );
    }

    let html = prepare_scene_html_for_runtime(
        &dyn_scene.html_bundle,
        &vendor_url,
        &events_url,
        &dyn_scene.slug,
        autoplay,
        interaction,
    );
    security_headers_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        html.into_bytes(),
        Some(SCENE_HTML_CSP),
    )
}

async fn ingest_bridge_event(
    State(state): State<Arc<RuntimeServerState>>,
    Path(token): Path<String>,
    Json(payload): Json<IncomingBridgeEvent>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(kind) = SceneBridgeEventKind::parse_str(&payload.kind) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let tour_state = payload
        .state
        .map(|s| s.chars().take(32).collect::<String>())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (kind == SceneBridgeEventKind::TourStateChanged && !payload.detail.is_empty())
                .then(|| payload.detail.chars().take(32).collect())
        });
    let _ = state.events_tx.send(SceneBridgeEvent {
        slug: payload.slug.chars().take(64).collect(),
        kind,
        detail: payload.detail.chars().take(512).collect(),
        tour_supported: payload.supported,
        tour_state,
        tour_elapsed_secs: payload.elapsed_secs.filter(|v| v.is_finite() && *v >= 0.0),
        tour_duration_secs: payload.duration_secs.filter(|v| v.is_finite() && *v >= 0.0),
    });
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenes::{bundled_three_r180_addon_paths, bundled_three_r180_module_js};

    fn parse_relative_esm_specifiers(source: &str) -> Vec<String> {
        let mut specs = Vec::new();
        let bytes = source.as_bytes();
        let mut i = 0;
        while i + 6 < bytes.len() {
            if bytes[i..].starts_with(b"from") {
                let mut p = i + 4;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                    let q = bytes[p];
                    let start = p + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != q {
                        end += 1;
                    }
                    if end < bytes.len() {
                        let s = &source[start..end];
                        if (s.starts_with("./") || s.starts_with("../"))
                            && !specs.iter().any(|x| x == s)
                        {
                            specs.push(s.to_string());
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
            i += 1;
        }
        specs
    }

    #[tokio::test]
    async fn vendor_three_module_core_and_addons_all_serve_200_javascript() {
        let srv = LocalSceneRuntimeServer::start().await.expect("start server");
        let client = reqwest::Client::new();

        for file in [
            "three.module.js",
            "three.module.min.js",
            "three.core.min.js",
            "three.core.js",
            "examples/jsm/postprocessing/EffectComposer.js",
            "examples/jsm/csm/CSM.js",
            "examples/jsm/controls/OrbitControls.js",
        ] {
            let url = format!("{}/s/{}/vendor/three@0.180.0/{file}", srv.base_origin(), srv.token);
            let resp = client.get(&url).send().await.expect("vendor fetch");
            assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {file}");
            let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
            assert!(ct.contains("text/javascript"), "expected text/javascript for {file}, got {ct}");
            assert!(!resp.bytes().await.expect("vendor bytes").is_empty());
        }

        // Verify all 27 bundled addons serve 200 text/javascript.
        for &addon in bundled_three_r180_addon_paths() {
            let url = format!("{}{addon}", srv.vendor_three_addons_base_url());
            let resp = client.get(&url).send().await.expect("addon fetch");
            assert_eq!(resp.status(), StatusCode::OK, "missing runtime route for {addon}");
            let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
            assert!(ct.contains("text/javascript"), "wrong mime for {addon}: {ct}");
        }

        let specs = parse_relative_esm_specifiers(bundled_three_r180_module_js());
        assert!(specs.iter().any(|s| s == "./three.core.min.js"));
        for spec in specs {
            let rel = spec.trim_start_matches("./");
            let url = format!("{}/s/{}/vendor/three@0.180.0/{rel}", srv.base_origin(), srv.token);
            let resp = client.get(&url).send().await.expect("fetch relative esm");
            assert_eq!(resp.status(), StatusCode::OK, "missing runtime route for {spec}");
            let body = resp.text().await.expect("relative esm text");
            assert!(body.len() > 300_000);
            assert!(parse_relative_esm_specifiers(&body).is_empty());
        }
    }

    #[tokio::test]
    async fn loopback_runtime_serves_registered_scenes_honest_404_and_tour_events() {
        let srv = LocalSceneRuntimeServer::start().await.expect("start server");
        let client = reqwest::Client::new();

        let bad_url = format!("{}/s/badtoken/scene/wave-garden", srv.base_origin());
        assert_eq!(client.get(&bad_url).send().await.unwrap().status(), StatusCode::FORBIDDEN);

        assert!(!srv.has_dynamic_scene("wave-garden"));
        let missing_url = srv.scene_url("wave-garden", false, true, SceneInteractionMode::Browse);
        assert_eq!(client.get(&missing_url).send().await.unwrap().status(), StatusCode::NOT_FOUND);

        srv.register_dynamic_scene(DynamicSceneRegistration {
            slug: "wave-garden".to_string(),
            title: "Wave Garden".to_string(),
            html_bundle: r#"<!doctype html><html><head><script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js","three/addons/":"https://cdn.jsdelivr.net/npm/three@0.174.0/examples/jsm/"}}</script></head><body><canvas id="c"></canvas></body></html>"#.to_string(),
            video_url: Some("https://example.com/wave.mp4".to_string()),
            cover_image_url: None,
        });
        assert!(srv.has_dynamic_scene("wave-garden"));

        let resp = client.get(&missing_url).send().await.expect("scene req");
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().contains_key(reqwest::header::CONTENT_SECURITY_POLICY));
        let html = resp.text().await.expect("scene html");
        assert!(html.contains("/vendor/three@0.180.0/three.module.js"));
        assert!(html.contains("/vendor/three@0.180.0/examples/jsm/"));
        assert!(html.contains("window.__FABUSHI_SCENE_HOST__"));

        let vid_url = srv.scene_url("wave-garden", true, true, SceneInteractionMode::Browse);
        let vid_resp = client.get(&vid_url).send().await.expect("video req");
        assert_eq!(vid_resp.status(), StatusCode::OK);
        assert!(vid_resp.text().await.expect("video html").contains("/video/wave-garden"));

        let mut rx = srv.subscribe_events();
        let ev_url = format!("{}/s/{}/events", srv.base_origin(), srv.token);
        for (payload, expected_kind) in [
            (serde_json::json!({ "slug": "wave-garden", "kind": "swipe_next", "detail": "" }), SceneBridgeEventKind::SwipeNext),
            (serde_json::json!({ "slug": "wave-garden", "kind": "error", "detail": "WebGL context lost" }), SceneBridgeEventKind::Error),
            (
                serde_json::json!({ "slug": "wave-garden", "kind": "tour_state_changed", "detail": "playing", "supported": true, "state": "playing", "elapsed_secs": 12.5, "duration_secs": 100.0 }),
                SceneBridgeEventKind::TourStateChanged,
            ),
            (
                serde_json::json!({ "slug": "wave-garden", "kind": "interaction_auto_takeover", "detail": "canvas_pointerdown" }),
                SceneBridgeEventKind::InteractionAutoTakeover,
            ),
        ] {
            let ev_resp = client.post(&ev_url).json(&payload).send().await.expect("event post");
            assert_eq!(ev_resp.status(), StatusCode::NO_CONTENT);
            let received = rx.recv().await.expect("receive bridge event");
            assert_eq!(received.kind, expected_kind);
            assert_eq!(received.slug, "wave-garden");
            if expected_kind == SceneBridgeEventKind::TourStateChanged {
                assert_eq!(received.tour_supported, Some(true));
                assert_eq!(received.tour_state.as_deref(), Some("playing"));
                assert_eq!(received.tour_elapsed_secs, Some(12.5));
                assert_eq!(received.tour_duration_secs, Some(100.0));
            } else if expected_kind == SceneBridgeEventKind::InteractionAutoTakeover {
                assert_eq!(received.takeover_reason(), Some("canvas_pointerdown"));
            }
        }

        assert!(srv.unregister_dynamic_scene("wave-garden"));
        assert!(!srv.has_dynamic_scene("wave-garden"));
        assert_eq!(client.get(&missing_url).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    }
}

