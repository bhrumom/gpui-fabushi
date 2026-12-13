//! Sandboxed local loopback runtime server (`127.0.0.1:0` + 128-bit CSPRNG capability token)
//! hosting live HTML/Canvas/WebGL/WebGPU/Three.js scenes, verified offline `.fapp` bundles,
//! cached cover images, zero-copy Three.js r180 vendor modules, optional local video files,
//! and bidirectional scene bridge events.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, oneshot};

use crate::apps::installer::FabushiAppInstaller;
use crate::apps::package::{FappVerificationPolicy, sha256_hex};

use super::disk_cache::SceneDiskCache;
use super::fapp_cache::{
    CachedPreparedHtml, HTML_CACHE_CONTROL, IMMUTABLE_ASSET_CACHE_CONTROL, PreparedHtmlCacheKey,
    PreparedResponseCache, if_none_match_matches, not_modified_response, parse_bool_query,
    security_headers_bytes_response, serve_local_video_file,
};
use super::fapp_serve::{
    FappHostBinding, FappRpcHandler, HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES, handle_fapp_rpc,
    serve_fapp_asset, serve_fapp_cover, serve_fapp_index,
};
use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::ram_stream::{
    RamFappMountStore, RamMountedAppSummary, RamStreamMountSpec, RemoteFappArchiveFetcher,
    RemoteFappMountRequest,
};
use super::runtime_html::{
    SceneInteractionMode, prepare_scene_html_for_runtime_with_options, render_video_stage_html,
};
use super::sanitize_scene_slug;
use super::tour_bridge::SceneDprMode;
use super::vendor::{prewarm_vendor_three_assets, resolve_vendor_three_asset};

const MAX_REGISTERED_SCENES: usize = 128;
const SCENE_LOOPBACK_CSP: &str = "default-src 'self' data: blob:; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob: data:; \
    style-src 'self' 'unsafe-inline' data: blob:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    worker-src 'self' blob: data:; \
    connect-src 'self' data: blob:; \
    font-src 'self' data: blob:; \
    object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

/// Dynamic HTML/Video scene registered into [`LocalSceneRuntimeServer`].
#[derive(Debug, Clone)]
pub struct DynamicSceneRegistration {
    pub slug: String,
    pub title: String,
    pub html_bundle: String,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
}

struct RegisteredSceneEntry {
    reg: DynamicSceneRegistration,
    local_video_path: Option<PathBuf>,
    html_sha256: String,
}

/// Runtime URL options for loopback `.fapp` and scene playback, preloading, mute, and DPR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneRuntimeUrlOptions {
    pub mode: SceneInteractionMode,
    pub autoplay_tour: bool,
    pub muted: bool,
    pub preload: bool,
    pub dpr: SceneDprMode,
}

/// Kind of event reported from the embedded scene WebView back to the host UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneBridgeEventKind {
    SwipeNext,
    SwipePrev,
    Ready,
    FirstFrameReady,
    ModeChanged,
    TourStateChanged,
    InteractionAutoTakeover,
    Error,
}

impl SceneBridgeEventKind {
    fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "swipe_next" => Some(Self::SwipeNext),
            "swipe_prev" => Some(Self::SwipePrev),
            "ready" => Some(Self::Ready),
            "first_frame_ready" => Some(Self::FirstFrameReady),
            "mode_changed" => Some(Self::ModeChanged),
            "tour_state_changed" => Some(Self::TourStateChanged),
            "interaction_auto_takeover" => Some(Self::InteractionAutoTakeover),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// Telemetry/gesture event posted by `window.__FABUSHI_SCENE_HOST__`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneBridgeEvent {
    pub slug: String,
    pub kind: SceneBridgeEventKind,
    pub detail: String,
    #[serde(default)]
    pub tour_supported: Option<bool>,
    #[serde(default)]
    pub tour_state: Option<String>,
    #[serde(default)]
    pub tour_elapsed_secs: Option<f32>,
    #[serde(default)]
    pub tour_duration_secs: Option<f32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub dpr_scale: Option<f32>,
    #[serde(default)]
    pub capability: Option<String>,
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
    #[serde(default)]
    muted: Option<String>,
    #[serde(default)]
    preload: Option<String>,
    #[serde(default)]
    dpr: Option<String>,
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
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    dpr_scale: Option<f32>,
    #[serde(default)]
    capability: Option<String>,
}

pub(super) struct RuntimeServerState {
    pub(super) token: String,
    scenes: RwLock<HashMap<String, RegisteredSceneEntry>>,
    pub(super) fapp_host: RwLock<Option<FappHostBinding>>,
    pub(super) ram_store: Arc<RamFappMountStore>,
    pub(super) response_cache: PreparedResponseCache,
    pub(super) events_tx: broadcast::Sender<SceneBridgeEvent>,
}

impl RuntimeServerState {
    pub(super) fn verify_token(&self, candidate: &str) -> bool {
        let a = self.token.as_bytes();
        let b = candidate.as_bytes();
        a.len() == b.len() && bool::from(a.ct_eq(b))
    }
}

/// Live sandboxed loopback HTTP runtime server for Fabushi Code Scenes and `.fapp` UI plugins.
pub struct LocalSceneRuntimeServer {
    addr: SocketAddr,
    token: String,
    state: Arc<RuntimeServerState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LocalSceneRuntimeServer {
    /// Starts a new loopback runtime server on `127.0.0.1:0` with a fresh 128-bit CSPRNG path token
    /// and eagerly pre-decompresses the offline Three.js r180 vendor bundle in a background thread.
    pub async fn start() -> Result<Self, String> {
        let mut token_bytes = [0u8; 16];
        getrandom::getrandom(&mut token_bytes)
            .map_err(|e| format!("failed to generate CSPRNG runtime token: {e}"))?;
        let token = hex::encode(token_bytes);
        let (events_tx, _) = broadcast::channel(256);

        let state = Arc::new(RuntimeServerState {
            token: token.clone(),
            scenes: RwLock::new(HashMap::new()),
            fapp_host: RwLock::new(None),
            ram_store: Arc::new(RamFappMountStore::default()),
            response_cache: PreparedResponseCache::default(),
            events_tx,
        });

        let app = Router::new()
            .route(
                "/s/{token}/vendor/three@0.180.0/{*path}",
                get(serve_three_vendor_file),
            )
            .route("/s/{token}/video/{slug}", get(serve_video_stream))
            .route("/s/{token}/scene/{slug}", get(serve_scene))
            .route("/s/{token}/scenes/{slug}", get(serve_scene))
            .route("/s/{token}/fapp/{app_id}", get(serve_fapp_index))
            .route("/s/{token}/fapp/{app_id}/", get(serve_fapp_index))
            .route("/s/{token}/fapp/{app_id}/cover", get(serve_fapp_cover))
            .route("/s/{token}/fapp/{app_id}/{*rel_path}", get(serve_fapp_asset))
            .route("/s/{token}/apps/{app_id}", get(serve_fapp_index))
            .route("/s/{token}/apps/{app_id}/", get(serve_fapp_index))
            .route("/s/{token}/apps/{app_id}/cover", get(serve_fapp_cover))
            .route("/s/{token}/apps/{app_id}/{*rel_path}", get(serve_fapp_asset))
            .route("/s/{token}/fapp-rpc/{app_id}", post(handle_fapp_rpc))
            .route("/s/{token}/apps-rpc/{app_id}", post(handle_fapp_rpc))
            .route("/s/{token}/events", post(ingest_bridge_event))
            .with_state(Arc::clone(&state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("failed to bind loopback scene runtime server: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read bound loopback address: {e}"))?;

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
        tokio::task::spawn_blocking(prewarm_vendor_three_assets);

        Ok(Self {
            addr,
            token,
            state,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn base_origin(&self) -> String {
        self.base_url()
    }

    /// Binds a [`FabushiAppInstaller`] and optional `fabushi.host.v1` JSON-RPC handler so verified
    /// offline `.fapp` bundles can be served directly via `/s/{token}/fapp/{app_id}/` and `/apps/{app_id}/`.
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

    /// Clears the bound `.fapp` installer & RPC handler.
    pub fn clear_fapp_host(&self) {
        *self.state.fapp_host.write() = None;
    }

    /// Mounts a directly streamed HTML entrypoint (plus optional lazy remote sub-asset fetcher)
    /// into this server's bounded `64 MiB` zero-disk RAM store.
    pub fn mount_ram_stream_index(
        &self,
        spec: RamStreamMountSpec,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_stream_index(spec)
    }

    /// Verifies and unpacks a `.fapp` archive directly into RAM with zero disk writes.
    pub fn mount_ram_fapp_bytes(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
    ) -> Result<RamMountedAppSummary, String> {
        self.state
            .ram_store
            .mount_ram_fapp_bytes(expected_app_id, raw_fapp_bytes)
    }

    /// Verifies (with explicit policy) and unpacks a `.fapp` archive directly into RAM with zero disk writes.
    pub fn mount_ram_fapp_bytes_with_policy(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_fapp_bytes_with_policy(expected_app_id, raw_fapp_bytes, policy)
    }

    /// Offloads `.fapp` ZIP verification & unpacking into RAM onto `tokio::task::spawn_blocking`.
    pub async fn mount_ram_fapp_bytes_async(
        &self,
        expected_app_id: Option<String>,
        raw_fapp_bytes: Vec<u8>,
        policy: FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_fapp_bytes_async(expected_app_id, raw_fapp_bytes, policy).await
    }

    /// Hydrates a remote `.fapp` using disk cache -> single-RTT multi-file ZIP -> stream fallback.
    pub async fn hydrate_remote_fapp(&self, req: RemoteFappMountRequest) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.hydrate_remote_fapp(req).await
    }

    pub fn set_ram_pinned_apps(&self, app_ids: &[&str]) { self.state.ram_store.set_pinned_apps(app_ids); }
    pub fn set_remote_fapp_archive_fetcher(&self, fetcher: Option<RemoteFappArchiveFetcher>) { self.state.ram_store.set_archive_fetcher(fetcher); }
    pub fn set_scene_disk_cache(&self, cache: Option<SceneDiskCache>) { self.state.ram_store.set_disk_cache(cache); }
    pub fn set_ram_verification_policy(&self, policy: FappVerificationPolicy) { self.state.ram_store.set_verification_policy(policy); }

    pub fn has_ram_mounted_app(&self, app_id: &str) -> bool {
        self.state.ram_store.contains(app_id)
    }

    pub fn ram_mounted_app_version(&self, app_id: &str) -> Option<String> {
        self.state.ram_store.mounted_version(app_id)
    }

    /// Returns the capability-scoped loopback entry URL for an installed or RAM-mounted `.fapp`.
    pub fn fapp_entry_url(
        &self,
        app_id: &str,
        mode: SceneInteractionMode,
        autoplay_tour: bool,
    ) -> String {
        let clean_app_id = app_id.trim();
        format!(
            "http://{}/s/{}/fapp/{}/?interaction={}&autoplay_tour={}",
            self.addr,
            self.token,
            clean_app_id,
            mode.as_str(),
            if autoplay_tour { "1" } else { "0" },
        )
    }

    /// Returns the capability-scoped loopback entry URL with full preload/mute/DPR controls.
    pub fn fapp_entry_url_with_options(&self, app_id: &str, opts: SceneRuntimeUrlOptions) -> String {
        let clean_app_id = app_id.trim();
        format!(
            "http://{}/s/{}/fapp/{}/?mode={}&autoplay={}&muted={}&preload={}&dpr={}",
            self.addr,
            self.token,
            clean_app_id,
            opts.mode.as_str(),
            u8::from(opts.autoplay_tour),
            u8::from(opts.muted),
            u8::from(opts.preload),
            opts.dpr.as_str(),
        )
    }

    /// Returns the capability-scoped loopback cover thumbnail URL (`/s/{token}/apps/{app_id}/cover`).
    pub fn fapp_cover_url(&self, app_id: &str) -> String {
        format!("http://{}/s/{}/apps/{}/cover", self.addr, self.token, app_id.trim())
    }

    /// Returns the local capability-scoped loopback URL for a registered scene.
    pub fn scene_url(
        &self,
        slug: &str,
        video_mode: bool,
        autoplay: bool,
        interaction: SceneInteractionMode,
    ) -> String {
        let clean_slug = sanitize_scene_slug(slug);
        format!(
            "http://{}/s/{}/scene/{}?mode={}&autoplay={}&interaction={}",
            self.addr,
            self.token,
            clean_slug,
            if video_mode { "video" } else { "code" },
            u8::from(autoplay),
            interaction.as_str(),
        )
    }

    /// Returns the local capability-scoped loopback URL for a registered scene with full options.
    pub fn scene_url_with_options(
        &self,
        slug: &str,
        video_mode: bool,
        opts: SceneRuntimeUrlOptions,
    ) -> String {
        let clean_slug = sanitize_scene_slug(slug);
        format!(
            "http://{}/s/{}/scenes/{}?mode={}&autoplay={}&interaction={}&muted={}&preload={}&dpr={}",
            self.addr,
            self.token,
            clean_slug,
            if video_mode { "video" } else { "code" },
            u8::from(opts.autoplay_tour),
            opts.mode.as_str(),
            u8::from(opts.muted),
            u8::from(opts.preload),
            opts.dpr.as_str(),
        )
    }

    /// Registers or updates a dynamic scene bundle served by this loopback server.
    pub fn register_dynamic_scene(&self, mut reg: DynamicSceneRegistration) {
        let slug = sanitize_scene_slug(&reg.slug);
        reg.slug = slug.clone();
        let html_sha256 = sha256_hex(reg.html_bundle.as_bytes());
        let mut map = self.state.scenes.write();
        if map.len() >= MAX_REGISTERED_SCENES && !map.contains_key(&slug) {
            if let Some(evict_key) = map.keys().next().cloned() {
                map.remove(&evict_key);
            }
        }
        map.insert(
            slug,
            RegisteredSceneEntry {
                reg,
                local_video_path: None,
                html_sha256,
            },
        );
    }

    pub fn register_scene(&self, reg: DynamicSceneRegistration) {
        self.register_dynamic_scene(reg);
    }

    pub fn has_dynamic_scene(&self, slug: &str) -> bool {
        let clean = sanitize_scene_slug(slug);
        self.state.scenes.read().contains_key(&clean)
    }

    /// Attaches a local video file for range-streaming under `/s/{token}/video/{slug}`.
    pub fn set_scene_local_video_path(&self, slug: &str, path: PathBuf) {
        let clean = sanitize_scene_slug(slug);
        if let Some(entry) = self.state.scenes.write().get_mut(&clean) {
            entry.local_video_path = Some(path);
        }
    }

    /// Subscribes to scene telemetry/swipe events emitted by embedded WebViews.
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

async fn serve_three_vendor_file(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, rel_path)): Path<(String, String)>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean = rel_path.trim().trim_start_matches('/');
    let Some(bytes) = resolve_vendor_three_asset(clean) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"three-r180-{}\"", &sha256_hex(clean.as_bytes())[..16]);
    if if_none_match_matches(&req_headers, &etag) {
        return not_modified_response(&etag, IMMUTABLE_ASSET_CACHE_CONTROL);
    }
    security_headers_bytes_response(
        StatusCode::OK,
        "application/javascript; charset=utf-8",
        Bytes::from_static(bytes),
        None,
        Some(&etag),
        Some(IMMUTABLE_ASSET_CACHE_CONTROL),
    )
}

async fn serve_video_stream(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean = sanitize_scene_slug(&slug);
    let path_opt = state
        .scenes
        .read()
        .get(&clean)
        .and_then(|entry| entry.local_video_path.clone());
    let Some(video_path) = path_opt else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_local_video_file(&video_path, &headers).await
}

async fn serve_scene(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
    Query(query): Query<SceneServeQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean = sanitize_scene_slug(&slug);
    let entry_opt = state
        .scenes
        .read()
        .get(&clean)
        .map(|e| (e.reg.clone(), e.local_video_path.clone(), e.html_sha256.clone()));
    let Some((reg, local_video_path, html_sha256)) = entry_opt else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let mode_raw = query.mode.as_deref().map(str::trim);
    let want_video = mode_raw.is_some_and(|m| m.eq_ignore_ascii_case("video"));
    let autoplay = parse_bool_query(query.autoplay.as_deref(), true);
    let muted = parse_bool_query(query.muted.as_deref(), false);
    let preload = parse_bool_query(query.preload.as_deref(), false);
    let dpr = query
        .dpr
        .as_deref()
        .map(SceneDprMode::parse_str)
        .unwrap_or(SceneDprMode::Auto);
    let interaction_raw = query.interaction.as_deref().or_else(|| {
        mode_raw.filter(|m| m.eq_ignore_ascii_case("browse") || m.eq_ignore_ascii_case("explore"))
    });
    let interaction = interaction_raw
        .map(SceneInteractionMode::parse_str)
        .unwrap_or(SceneInteractionMode::Browse);

    let events_url = format!("/s/{}/events", state.token);
    let vendor_url = format!("/s/{}/vendor/three@0.180.0/three.module.js", state.token);

    if want_video {
        let local_video_url = local_video_path
            .as_ref()
            .map(|_| format!("/s/{}/video/{}", state.token, clean));
        if let Some(video_src) = local_video_url.or(reg.video_url.clone()) {
            let html = render_video_stage_html(
                &video_src,
                reg.cover_image_url.as_deref(),
                &reg.title,
                &events_url,
                &clean,
            );
            let video_etag = format!("\"scene-video-{}\"", &sha256_hex(html.as_bytes())[..16]);
            if if_none_match_matches(&req_headers, &video_etag) {
                return not_modified_response(&video_etag, HTML_CACHE_CONTROL);
            }
            return security_headers_bytes_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                Bytes::from(html.into_bytes()),
                Some(SCENE_LOOPBACK_CSP),
                Some(&video_etag),
                Some(HTML_CACHE_CONTROL),
            );
        }
    }

    if reg.html_bundle.trim().is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }

    let cache_key = PreparedHtmlCacheKey {
        app_or_slug: format!("scene:{clean}"),
        slot: "scene",
        sha256: html_sha256.clone(),
        interaction,
        autoplay_tour: autoplay,
        muted,
        preload,
        dpr,
    };
    if let Some(cached) = state.response_cache.get_html(&cache_key) {
        if if_none_match_matches(&req_headers, &cached.etag) {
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

    let html = if reg.html_bundle.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES {
        let raw_bundle = reg.html_bundle;
        let slug_bg = clean.clone();
        match tokio::task::spawn_blocking(move || {
            prepare_scene_html_for_runtime_with_options(
                &raw_bundle, &vendor_url, &events_url, &slug_bg, autoplay, interaction, muted, preload, dpr,
            )
        })
        .await
        {
            Ok(rendered) => rendered,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        prepare_scene_html_for_runtime_with_options(
            &reg.html_bundle, &vendor_url, &events_url, &clean, autoplay, interaction, muted, preload, dpr,
        )
    };
    let etag = format!(
        "\"scene-html-{}-{}-{}-{}-{}-{}\"",
        &html_sha256[..html_sha256.len().min(16)],
        interaction.as_str(),
        u8::from(autoplay),
        u8::from(muted),
        u8::from(preload),
        dpr.as_str(),
    );
    let body = Bytes::from(html.into_bytes());
    state.response_cache.insert_html(
        cache_key,
        CachedPreparedHtml {
            body: body.clone(),
            etag: etag.clone(),
            csp: SCENE_LOOPBACK_CSP.to_string(),
        },
    );

    if if_none_match_matches(&req_headers, &etag) {
        return not_modified_response(&etag, HTML_CACHE_CONTROL);
    }
    security_headers_bytes_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        body,
        Some(SCENE_LOOPBACK_CSP),
        Some(&etag),
        Some(HTML_CACHE_CONTROL),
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
    let clean_state = payload
        .state
        .map(|s| s.chars().take(32).collect::<String>())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (kind == SceneBridgeEventKind::TourStateChanged && !payload.detail.is_empty())
                .then(|| payload.detail.chars().take(32).collect())
        });
    let clean_cap = payload
        .capability
        .as_deref()
        .and_then(SceneRuntimeCapability::parse_str)
        .map(|c| c.as_str().to_string());
    let _ = state.events_tx.send(SceneBridgeEvent {
        slug: sanitize_scene_slug(&payload.slug),
        kind,
        detail: payload.detail.chars().take(512).collect(),
        tour_supported: payload.supported,
        tour_state: clean_state,
        tour_elapsed_secs: payload.elapsed_secs.filter(|v| v.is_finite() && *v >= 0.0),
        tour_duration_secs: payload.duration_secs.filter(|v| v.is_finite() && *v > 0.0),
        fps: payload.fps.map(|v| v.min(240)),
        dpr_scale: payload
            .dpr_scale
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 8.0),
        capability: clean_cap,
    });
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::super::fapp_cache::parse_byte_range;
    use super::*;

    #[test]
    fn parse_byte_range_handles_standard_and_open_ended_ranges() {
        assert_eq!(parse_byte_range("bytes=0-1023", 4096), Some((0, 1023)));
        assert_eq!(parse_byte_range("bytes=100-", 500), Some((100, 499)));
        assert_eq!(parse_byte_range("bytes=-128", 500), Some((372, 499)));
        assert_eq!(parse_byte_range("bytes=9999-", 500), None);
        assert_eq!(parse_byte_range("items=0-5", 500), None);
    }

    #[tokio::test]
    async fn loopback_runtime_server_serves_vendor_dynamic_scene_ram_stream_and_events() {
        let srv = LocalSceneRuntimeServer::start().await.expect("start server");
        let mut rx = srv.subscribe_events();
        let client = reqwest::Client::new();

        let bad_url = format!("{}/s/wrong-token/vendor/three@0.180.0/three.module.js", srv.base_url());
        assert_eq!(client.get(&bad_url).send().await.unwrap().status(), StatusCode::FORBIDDEN);

        let vendor_url = format!("{}/s/{}/vendor/three@0.180.0/three.module.js", srv.base_url(), srv.token());
        let vr = client.get(&vendor_url).send().await.unwrap();
        assert_eq!(vr.status(), StatusCode::OK);
        let vetag = vr.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        assert_eq!(client.get(&vendor_url).header(reqwest::header::IF_NONE_MATCH, &vetag).send().await.unwrap().status(), StatusCode::NOT_MODIFIED);

        srv.register_dynamic_scene(DynamicSceneRegistration {
            slug: "wave-garden".into(),
            title: "Wave Garden".into(),
            html_bundle: r#"<!doctype html><html><head><script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js"}}</script></head><body><canvas id="c"></canvas></body></html>"#.into(),
            video_url: Some("https://example.com/wave.mp4".into()),
            cover_image_url: None,
        });
        assert!(srv.has_dynamic_scene("wave-garden"));
        let preload_url = srv.scene_url_with_options("wave-garden", false, SceneRuntimeUrlOptions { mode: SceneInteractionMode::Explore, autoplay_tour: false, muted: true, preload: true, dpr: SceneDprMode::Turbo });
        let body = client.get(&preload_url).send().await.unwrap().text().await.unwrap();
        assert!(body.contains("/vendor/three@0.180.0/three.module.js") && body.contains(r#""capability":"passive_cinema""#));

        srv.mount_ram_stream_index(RamStreamMountSpec {
            app_id: "io.fabushi.stream.apollo".into(), version: "1.0.0".into(), slug: "apollo".into(),
            package_sha256: String::new(), entry_rel_path: "ui/web/index.html".into(),
            html_bytes: b"<!doctype html><html><body><canvas></canvas></body></html>".to_vec(),
            html_sha256: None, manifest: None, interactive: None, category: Some("entertainment".into()), remote_fetcher: None,
        }).expect("mount ram stream");
        assert!(srv.has_ram_mounted_app("io.fabushi.stream.apollo"));
        let ram_body = client.get(srv.fapp_entry_url("io.fabushi.stream.apollo", SceneInteractionMode::Browse, true)).send().await.unwrap().text().await.unwrap();
        assert!(ram_body.contains(r#""capability":"passive_cinema""#));

        let events_url = format!("{}/s/{}/events", srv.base_url(), srv.token());
        assert_eq!(client.post(&events_url).json(&serde_json::json!({"slug":"wave-garden","kind":"first_frame_ready","detail":"preload","fps":60,"dpr_scale":1.5,"capability":"passive_cinema"})).send().await.unwrap().status(), StatusCode::NO_CONTENT);
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.kind, SceneBridgeEventKind::FirstFrameReady);
        assert_eq!(ev.capability.as_deref(), Some("passive_cinema"));
    }
}
