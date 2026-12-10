//! Sandboxed loopback runtime server (`127.0.0.1:0`) for live interactive Fabushi Code Scenes.
//!
//! Serves bundled and server-published HTML/JS/WebGL2 scenes on an ephemeral localhost port
//! protected by a 128-bit random capability token path (`/s/<token>/...`), enabling ES module
//! importmaps, WebGL2, Web Workers, and WebAudio identically in macOS `WKWebView` and
//! Windows/Linux `CefEngineSurface`, while pushing Douyin swipe/ready gestures reactively over
//! a `tokio::sync::broadcast` channel.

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

use super::builtin_html::{
    SceneInteractionMode, prepare_scene_html_for_runtime, render_video_stage_html,
};
use super::catalog::{
    builtin_scene_by_slug, builtin_scene_html_by_slug, builtin_scene_poster_by_slug,
    bundled_three_r180_module_js,
};

/// Dynamic scene bundle registered into the local loopback runtime (e.g. fetched from server or
/// newly published by the user).
#[derive(Debug, Clone)]
pub struct DynamicSceneRegistration {
    pub slug: String,
    pub title: String,
    pub html_bundle: String,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
}

/// Typed event pushed from an active live code scene back to the Desktop host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneBridgeEventKind {
    SwipeNext,
    SwipePrev,
    Ready,
    ModeChanged,
}

impl SceneBridgeEventKind {
    fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "swipe_next" => Some(Self::SwipeNext),
            "swipe_prev" => Some(Self::SwipePrev),
            "ready" => Some(Self::Ready),
            "mode_changed" => Some(Self::ModeChanged),
            _ => None,
        }
    }
}

/// Reactive event emitted by the loopback scene runtime server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneBridgeEvent {
    pub slug: String,
    pub kind: SceneBridgeEventKind,
    pub detail: String,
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
}

struct RuntimeServerState {
    token: String,
    dynamic_scenes: RwLock<HashMap<String, DynamicSceneRegistration>>,
    events_tx: broadcast::Sender<SceneBridgeEvent>,
    http_client: reqwest::Client,
}

impl RuntimeServerState {
    fn verify_token(&self, candidate: &str) -> bool {
        let expected = self.token.as_bytes();
        let actual = candidate.as_bytes();
        expected.len() == actual.len() && bool::from(expected.ct_eq(actual))
    }
}

/// Process-local loopback HTTP server powering live WebGL2/Three.js code scenes.
pub struct LocalSceneRuntimeServer {
    addr: SocketAddr,
    token: String,
    state: Arc<RuntimeServerState>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl LocalSceneRuntimeServer {
    /// Starts an isolated loopback runtime server on `127.0.0.1:0` using the supplied Tokio handle.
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
            events_tx,
            http_client,
        });

        let app = Router::new()
            .route(
                "/s/{token}/vendor/three@0.180.0/three.module.js",
                get(serve_three_vendor),
            )
            .route("/s/{token}/poster/{slug}", get(serve_poster))
            .route("/s/{token}/video/{slug}", get(serve_video_stream))
            .route("/s/{token}/scene/{slug}", get(serve_scene))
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

    /// Returns the local `http://127.0.0.1:<port>` origin.
    pub fn base_origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Returns the capability-scoped URL for rendering a scene in `code` or `video` mode.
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

    /// Returns the capability-scoped URL for a built-in poster image.
    pub fn poster_url(&self, slug: &str) -> String {
        format!("http://{}/s/{}/poster/{}", self.addr, self.token, slug.trim())
    }

    /// Registers or updates a dynamic (server-fetched or freshly published) HTML scene bundle.
    pub fn register_dynamic_scene(&self, entry: DynamicSceneRegistration) {
        let key = entry.slug.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        self.state.dynamic_scenes.write().insert(key, entry);
    }

    /// Subscribes to live gesture & readiness events emitted by mounted scenes.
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

fn security_headers_response(status: StatusCode, content_type: &'static str, body: Vec<u8>) -> Response {
    let mut resp = (status, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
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
    resp
}

async fn serve_three_vendor(
    State(state): State<Arc<RuntimeServerState>>,
    Path(token): Path<String>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = security_headers_response(
        StatusCode::OK,
        "text/javascript; charset=utf-8",
        bundled_three_r180_module_js().as_bytes().to_vec(),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    resp
}

async fn serve_poster(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some((bytes, mime)) = builtin_scene_poster_by_slug(&slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp = security_headers_response(StatusCode::OK, mime, bytes.to_vec());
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
        .and_then(|s| s.video_url.clone())
        .or_else(|| {
            builtin_scene_by_slug(&slug_key)
                .and_then(|s| s.video_url.map(std::string::ToString::to_string))
        });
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

    let dynamic = state
        .dynamic_scenes
        .read()
        .get(&slug.trim().to_ascii_lowercase())
        .cloned();

    if let Some(dyn_scene) = dynamic {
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
        return security_headers_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            html.into_bytes(),
        );
    }

    let Some(seed) = builtin_scene_by_slug(&slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if video_mode && seed.video_url.is_some() {
        let proxy_video_url = format!("/s/{}/video/{}", state.token, seed.slug);
        let poster = builtin_scene_poster_by_slug(seed.slug)
            .map(|_| format!("/s/{}/poster/{}", state.token, seed.slug));
        let html = render_video_stage_html(
            &proxy_video_url,
            poster.as_deref(),
            seed.title,
            &events_url,
            seed.slug,
        );
        return security_headers_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            html.into_bytes(),
        );
    }

    let Some(raw_html) = builtin_scene_html_by_slug(seed.slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let prepared = prepare_scene_html_for_runtime(
        raw_html,
        &vendor_url,
        &events_url,
        seed.slug,
        autoplay,
        interaction,
    );
    security_headers_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        prepared.into_bytes(),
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
    let _ = state.events_tx.send(SceneBridgeEvent {
        slug: payload.slug.chars().take(64).collect(),
        kind,
        detail: payload.detail.chars().take(128).collect(),
    });
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenes::SCENE_SLUG_THE_PILOT;

    #[tokio::test]
    async fn loopback_runtime_serves_the_pilot_vendor_poster_and_events() {
        let srv = LocalSceneRuntimeServer::start().await.expect("start server");
        let client = reqwest::Client::new();

        // 1. Wrong capability token is rejected fail-closed.
        let bad_url = format!("{}/s/badtoken/scene/{}", srv.base_origin(), SCENE_SLUG_THE_PILOT);
        let bad_resp = client.get(&bad_url).send().await.expect("bad token req");
        assert_eq!(bad_resp.status(), StatusCode::FORBIDDEN);

        let bad_vid = format!("{}/s/badtoken/video/{}", srv.base_origin(), SCENE_SLUG_THE_PILOT);
        let bad_vid_resp = client.get(&bad_vid).send().await.expect("bad video token req");
        assert_eq!(bad_vid_resp.status(), StatusCode::FORBIDDEN);

        let missing_vid = format!("{}/s/{}/video/does-not-exist", srv.base_origin(), srv.token);
        let missing_vid_resp = client.get(&missing_vid).send().await.expect("missing video req");
        assert_eq!(missing_vid_resp.status(), StatusCode::NOT_FOUND);

        // 2. Valid token serves prepared `The Pilot` with local vendor three.js importmap.
        let scene_url = srv.scene_url(
            SCENE_SLUG_THE_PILOT,
            false,
            true,
            SceneInteractionMode::Browse,
        );
        let resp = client.get(&scene_url).send().await.expect("scene req");
        assert_eq!(resp.status(), StatusCode::OK);
        let html = resp.text().await.expect("scene html");
        assert!(html.contains("/vendor/three@0.180.0/three.module.js"));
        assert!(html.contains("window.__FABUSHI_SCENE_HOST__"));

        // 3. Video mode serves the MP4 cinema stage routed through loopback video proxy.
        let vid_url = srv.scene_url(
            SCENE_SLUG_THE_PILOT,
            true,
            true,
            SceneInteractionMode::Browse,
        );
        let vid_resp = client.get(&vid_url).send().await.expect("video req");
        assert_eq!(vid_resp.status(), StatusCode::OK);
        let vid_html = vid_resp.text().await.expect("video html");
        assert!(vid_html.contains(&format!("/video/{SCENE_SLUG_THE_PILOT}")));

        // 4. Poster JPEG serves cleanly.
        let poster_resp = client
            .get(srv.poster_url(SCENE_SLUG_THE_PILOT))
            .send()
            .await
            .expect("poster req");
        assert_eq!(poster_resp.status(), StatusCode::OK);
        assert!(poster_resp.bytes().await.expect("poster bytes").len() > 20_000);

        // 5. Bridge swipe event flows reactively through broadcast receiver.
        let mut rx = srv.subscribe_events();
        let ev_url = format!("{}/s/{}/events", srv.base_origin(), srv.token);
        let ev_resp = client
            .post(&ev_url)
            .json(&serde_json::json!({
                "slug": SCENE_SLUG_THE_PILOT,
                "kind": "swipe_next",
                "detail": ""
            }))
            .send()
            .await
            .expect("event post");
        assert_eq!(ev_resp.status(), StatusCode::NO_CONTENT);
        let received = rx.recv().await.expect("receive bridge event");
        assert_eq!(received.kind, SceneBridgeEventKind::SwipeNext);
        assert_eq!(received.slug, SCENE_SLUG_THE_PILOT);
    }
}
