//! Sandboxed local loopback runtime server (`127.0.0.1:0` + 128-bit CSPRNG capability token)
//! hosting live HTML/Canvas/WebGL/WebGPU/Three.js scenes, verified offline `.fapp` bundles,
//! persistent AOT prepared-HTML caches, cached cover images, zero-copy Three.js r180 vendor
//! modules, local video streaming, and bridge telemetry.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, Semaphore, broadcast, oneshot, watch};

use crate::apps::installer::FabushiAppInstaller;
use crate::apps::package::{FappVerificationPolicy, sha256_hex};

use super::disk_cache::{
    DEFAULT_PREPARED_DISK_CACHE_MAX_BYTES, DEFAULT_PREPARED_DISK_CACHE_MAX_ENTRIES, SceneDiskCache,
};
use super::fapp_cache::{
    HTML_CACHE_CONTROL, PreparedHtmlCacheKey, PreparedResponseCache, cached_html_response,
    if_none_match_matches, not_modified_response, parse_bool_query,
    security_headers_bytes_response, serve_local_video_file, serve_three_vendor_file,
};
use super::fapp_serve::{
    FappHostBinding, FappRpcHandler, HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES, handle_fapp_rpc,
    serve_fapp_asset, serve_fapp_cover, serve_fapp_index,
};
use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::ram_stream::{
    RamFappMountStore, RamMountedAppSummary, RamStreamMountSpec, RemoteFappArchiveFetcher,
    RemoteFappMountRequest, schedule_fapp_aot_preprepare, schedule_ram_app_aot_preprepare,
};
use super::runtime_html::{
    PREPARED_TOKEN_PLACEHOLDER, SceneInteractionMode, build_fapp_html_etag, epoch_etag_tag,
    finalize_prepared_html, is_patchable_session_token,
    prepare_scene_html_for_runtime_with_options, render_video_stage_html,
};
use super::sanitize_scene_slug;
use super::tour_bridge::SceneDprMode;
use super::vendor::prewarm_vendor_three_assets;

const MAX_REGISTERED_SCENES: usize = 128;
const MAX_CONCURRENT_AOT_PREPREPARE: usize = 2;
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
    #[serde(default)]
    pub frame_ms: Option<f32>,
    #[serde(default)]
    pub drs_scale: Option<f32>,
    #[serde(default)]
    pub governor_active: Option<bool>,
}

impl SceneBridgeEvent {
    /// Returns the takeover reason when `kind == SceneBridgeEventKind::InteractionAutoTakeover`.
    pub fn takeover_reason(&self) -> Option<&str> {
        (self.kind == SceneBridgeEventKind::InteractionAutoTakeover).then_some(self.detail.as_str())
    }
}

#[derive(Debug, Deserialize)]
struct SceneServeQuery {
    #[serde(default)] mode: Option<String>,
    #[serde(default)] autoplay: Option<String>,
    #[serde(default)] interaction: Option<String>,
    #[serde(default)] muted: Option<String>,
    #[serde(default)] preload: Option<String>,
    #[serde(default)] dpr: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IncomingBridgeEvent {
    #[serde(default)] slug: String,
    #[serde(default)] kind: String,
    #[serde(default)] detail: String,
    #[serde(default)] supported: Option<bool>,
    #[serde(default)] state: Option<String>,
    #[serde(default)] elapsed_secs: Option<f32>,
    #[serde(default)] duration_secs: Option<f32>,
    #[serde(default)] fps: Option<u32>,
    #[serde(default)] dpr_scale: Option<f32>,
    #[serde(default)] capability: Option<String>,
    #[serde(default)] frame_ms: Option<f32>,
    #[serde(default)] drs_scale: Option<f32>,
    #[serde(default)] governor_active: Option<bool>,
}

fn encode_dpr_mode(dpr: SceneDprMode) -> u8 {
    match dpr { SceneDprMode::Auto => 0, SceneDprMode::Crisp => 1, SceneDprMode::Turbo => 2, SceneDprMode::Extreme => 3 }
}

fn decode_dpr_mode(code: u8) -> SceneDprMode {
    match code { 1 => SceneDprMode::Crisp, 2 => SceneDprMode::Turbo, 3 => SceneDprMode::Extreme, _ => SceneDprMode::Auto }
}

pub(super) struct RuntimeServerState {
    pub(super) token: String,
    scenes: RwLock<HashMap<String, RegisteredSceneEntry>>,
    pub(super) fapp_host: RwLock<Option<FappHostBinding>>,
    pub(super) ram_store: Arc<RamFappMountStore>,
    pub(super) response_cache: PreparedResponseCache,
    pub(super) events_tx: broadcast::Sender<SceneBridgeEvent>,
    active_dpr: AtomicU8,
    active_muted: AtomicBool,
    aot_preprepare_enabled: AtomicBool,
    pub(super) aot_semaphore: Semaphore,
    pub(super) aot_in_flight: Mutex<HashMap<PreparedHtmlCacheKey, watch::Receiver<bool>>>,
    pub(super) aot_active_count: AtomicUsize,
    pub(super) aot_idle_notify: Notify,
}

impl RuntimeServerState {
    pub(super) fn verify_token(&self, candidate: &str) -> bool {
        let (a, b) = (self.token.as_bytes(), candidate.as_bytes());
        a.len() == b.len() && bool::from(a.ct_eq(b))
    }
    pub(super) fn active_dpr_mode(&self) -> SceneDprMode { decode_dpr_mode(self.active_dpr.load(Ordering::Acquire)) }
    pub(super) fn set_active_dpr_mode(&self, dpr: SceneDprMode) { self.active_dpr.store(encode_dpr_mode(dpr), Ordering::Release); }
    pub(super) fn active_muted(&self) -> bool { self.active_muted.load(Ordering::Acquire) }
    pub(super) fn is_aot_preprepare_enabled(&self) -> bool { self.aot_preprepare_enabled.load(Ordering::Acquire) }

    pub(super) fn observe_request_prefs(&self, dpr: Option<SceneDprMode>, muted: Option<bool>, preload: bool) {
        if let Some(d) = dpr { self.set_active_dpr_mode(d); }
        if !preload && let Some(m) = muted { self.active_muted.store(m, Ordering::Release); }
    }

    /// Spawns a fire-and-forget blocking L2 disk write tracked by `aot_active_count` so HTTP
    /// responses never block on `fsync` while `wait_for_aot_idle()` drains cleanly in tests.
    pub(super) fn spawn_background_disk_write<F>(self: &Arc<Self>, work: F)
    where
        F: FnOnce() + Send + 'static,
    {
        struct ActiveDrop(Arc<RuntimeServerState>);
        impl Drop for ActiveDrop {
            fn drop(&mut self) {
                if self.0.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
                    self.0.aot_idle_notify.notify_waiters();
                }
            }
        }
        self.aot_active_count.fetch_add(1, Ordering::AcqRel);
        let guard = ActiveDrop(Arc::clone(self));
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            work();
        });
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
    /// Starts an isolated ephemeral loopback server (`127.0.0.1:0` + fresh 128-bit CSPRNG token).
    pub async fn start() -> Result<Self, String> {
        let token = super::origin_store::generate_csprng_runtime_token()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("failed to bind loopback scene runtime server: {e}"))?;
        Self::start_bound(listener, token).await
    }

    /// Starts with a deterministic preferred loopback port (`47301..=47316`, falling back to `:0`)
    /// and a persistent owner-only (`0600`) 128-bit origin token so `WKWebView` retains HTTP,
    /// JSC bytecode, and ANGLE/Metal shader caches across Desktop restarts.
    pub async fn start_persistent() -> Result<Self, String> {
        Self::start_persistent_with_port_base(super::origin_store::DEFAULT_SCENE_RUNTIME_PORT_START)
            .await
    }

    /// Starts with a persistent origin token and custom preferred loopback start port.
    pub async fn start_persistent_with_port_base(start_port: u16) -> Result<Self, String> {
        let token = match super::origin_store::default_scene_origin_token_path() {
            Some(path) => super::origin_store::load_or_create_persistent_origin_token(&path)?,
            None => super::origin_store::generate_csprng_runtime_token()?,
        };
        let listener = super::origin_store::bind_preferred_loopback_listener(
            start_port,
            super::origin_store::DEFAULT_SCENE_RUNTIME_PORT_SPAN,
        )
        .await?;
        Self::start_bound(listener, token).await
    }

    async fn start_bound(
        listener: tokio::net::TcpListener,
        token: String,
    ) -> Result<Self, String> {
        let (events_tx, _) = broadcast::channel(256);

        #[cfg(not(test))]
        let response_cache = PreparedResponseCache::open_default();
        #[cfg(test)]
        let response_cache = PreparedResponseCache::default();

        let state = Arc::new(RuntimeServerState {
            token: token.clone(),
            scenes: RwLock::new(HashMap::new()),
            fapp_host: RwLock::new(None),
            ram_store: Arc::new(RamFappMountStore::default()),
            response_cache,
            events_tx,
            active_dpr: AtomicU8::new(encode_dpr_mode(SceneDprMode::Auto)),
            active_muted: AtomicBool::new(false),
            aot_preprepare_enabled: AtomicBool::new(true),
            aot_semaphore: Semaphore::new(MAX_CONCURRENT_AOT_PREPREPARE),
            aot_in_flight: Mutex::new(HashMap::new()),
            aot_active_count: AtomicUsize::new(0),
            aot_idle_notify: Notify::new(),
        });

        let weak_state = Arc::downgrade(&state);
        state.ram_store.set_on_mount_hook(Some(Arc::new(move |ram_app| {
            if let Some(st) = weak_state.upgrade() {
                schedule_ram_app_aot_preprepare(st, ram_app);
            }
        })));

        let app = Router::new()
            .route("/s/{token}/vendor/three@0.180.0/{*path}", get(serve_three_vendor_file))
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

        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read bound loopback address: {e}"))?;

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move { let _ = shutdown_rx.await; })
                .await;
        });
        tokio::task::spawn_blocking(prewarm_vendor_three_assets);

        Ok(Self { addr, token, state, shutdown_tx: Some(shutdown_tx) })
    }

    pub fn addr(&self) -> SocketAddr { self.addr }
    pub fn token(&self) -> &str { &self.token }
    pub fn base_url(&self) -> String { format!("http://{}", self.addr) }
    pub fn base_origin(&self) -> String { self.base_url() }

    /// Binds a [`FabushiAppInstaller`] and optional `fabushi.host.v1` JSON-RPC handler so verified
    /// offline `.fapp` bundles can be served directly via `/s/{token}/fapp/{app_id}/` and `/apps/{app_id}/`.
    pub fn set_fapp_host(
        &self,
        installer: Arc<FabushiAppInstaller>,
        rpc_handler: Option<FappRpcHandler>,
    ) {
        *self.state.fapp_host.write() = Some(FappHostBinding { installer, rpc_handler });
    }

    pub fn clear_fapp_host(&self) { *self.state.fapp_host.write() = None; }

    /// Configures the persistent L2 prepared-HTML & rewritten-JS disk cache directory (`None` disables L2).
    pub fn set_prepared_cache_dir(&self, dir: Option<PathBuf>) {
        self.set_prepared_cache_dir_with_limits(
            dir,
            DEFAULT_PREPARED_DISK_CACHE_MAX_BYTES,
            DEFAULT_PREPARED_DISK_CACHE_MAX_ENTRIES,
        );
    }

    /// Configures the persistent L2 prepared-HTML disk cache directory with explicit byte/entry caps.
    pub fn set_prepared_cache_dir_with_limits(
        &self,
        dir: Option<PathBuf>,
        max_bytes: u64,
        max_entries: usize,
    ) {
        self.state
            .response_cache
            .set_disk_cache_dir(dir, max_bytes, max_entries);
    }

    /// Overrides the version-salted runtime cache epoch (clears stale L1 entries immediately).
    pub fn set_prepared_cache_epoch(&self, epoch: impl Into<String>) {
        self.state.response_cache.set_cache_epoch(epoch.into());
    }

    pub fn prepared_cache_epoch(&self) -> String {
        self.state.response_cache.cache_epoch()
    }

    /// Updates the active DPR tier used by proactive background AOT pre-prepare jobs.
    pub fn set_active_dpr_mode(&self, dpr: SceneDprMode) {
        self.state.set_active_dpr_mode(dpr);
    }

    pub fn active_dpr_mode(&self) -> SceneDprMode {
        self.state.active_dpr_mode()
    }

    /// Enables or disables proactive background AOT HTML pre-prepare on RAM mounts & hydration.
    pub fn set_aot_preprepare_enabled(&self, enabled: bool) {
        self.state.aot_preprepare_enabled.store(enabled, Ordering::Release);
    }

    /// Schedules a low-priority background AOT pre-prepare for `app_id` (RAM-mounted or installed).
    pub fn prewarm_fapp_aot(&self, app_id: &str) {
        schedule_fapp_aot_preprepare(Arc::clone(&self.state), app_id);
    }

    /// Awaits completion of all currently scheduled background AOT pre-prepare & L2 flush tasks.
    pub async fn wait_for_aot_idle(&self) {
        loop {
            let notified = self.state.aot_idle_notify.notified();
            if self.state.aot_active_count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub fn mount_ram_stream_index(
        &self,
        spec: RamStreamMountSpec,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_stream_index(spec)
    }

    pub fn mount_ram_fapp_bytes(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_fapp_bytes(expected_app_id, raw_fapp_bytes)
    }

    pub fn mount_ram_fapp_bytes_with_policy(
        &self,
        expected_app_id: Option<&str>,
        raw_fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_fapp_bytes_with_policy(expected_app_id, raw_fapp_bytes, policy)
    }

    pub async fn mount_ram_fapp_bytes_async(
        &self,
        expected_app_id: Option<String>,
        raw_fapp_bytes: Vec<u8>,
        policy: FappVerificationPolicy,
    ) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.mount_ram_fapp_bytes_async(expected_app_id, raw_fapp_bytes, policy).await
    }

    pub async fn hydrate_remote_fapp(&self, req: RemoteFappMountRequest) -> Result<RamMountedAppSummary, String> {
        self.state.ram_store.hydrate_remote_fapp(req).await
    }

    pub async fn hydrate_bidirectional_window(
        &self,
        feed_requests: Vec<RemoteFappMountRequest>,
        active_idx: usize,
        swipe_dir: i8,
    ) -> Vec<Result<RamMountedAppSummary, String>> {
        self.state
            .ram_store
            .hydrate_bidirectional_window(feed_requests, active_idx, swipe_dir)
            .await
    }

    pub fn set_feed_sequence(&self, app_ids: &[&str]) { self.state.ram_store.set_feed_sequence(app_ids); }
    pub fn prewarm_bidirectional_window(&self, active_app_id: &str, swipe_dir: i8) -> Vec<String> {
        super::ram_stream_hydrate::resolve_and_prewarm_bidirectional_window(
            &self.state, active_app_id, swipe_dir, true,
        )
    }

    pub fn set_ram_pinned_apps(&self, app_ids: &[&str]) {
        self.state.ram_store.set_pinned_apps(app_ids);
        for id in app_ids {
            schedule_fapp_aot_preprepare(Arc::clone(&self.state), id);
        }
    }

    pub fn set_poster_cache(&self, cache: Option<Arc<super::poster_cache::ScenePosterCache>>) { self.state.ram_store.set_poster_cache(cache); }
    pub fn poster_cache(&self) -> Option<Arc<super::poster_cache::ScenePosterCache>> { self.state.ram_store.poster_cache() }
    pub fn set_remote_fapp_archive_fetcher(&self, fetcher: Option<RemoteFappArchiveFetcher>) { self.state.ram_store.set_archive_fetcher(fetcher); }
    pub fn set_scene_disk_cache(&self, cache: Option<SceneDiskCache>) { self.state.ram_store.set_disk_cache(cache); }
    pub fn set_ram_verification_policy(&self, policy: FappVerificationPolicy) { self.state.ram_store.set_verification_policy(policy); }
    pub fn has_ram_mounted_app(&self, app_id: &str) -> bool { self.state.ram_store.contains(app_id) }
    pub fn ram_mounted_app_version(&self, app_id: &str) -> Option<String> { self.state.ram_store.mounted_version(app_id) }

    pub fn fapp_entry_url(&self, app_id: &str, mode: SceneInteractionMode, autoplay_tour: bool) -> String {
        format!(
            "http://{}/s/{}/fapp/{}/?interaction={}&autoplay_tour={}",
            self.addr, self.token, app_id.trim(), mode.as_str(), u8::from(autoplay_tour),
        )
    }

    pub fn fapp_entry_url_with_options(&self, app_id: &str, opts: SceneRuntimeUrlOptions) -> String {
        format!(
            "http://{}/s/{}/fapp/{}/?mode={}&autoplay={}&muted={}&preload={}&dpr={}",
            self.addr, self.token, app_id.trim(), opts.mode.as_str(),
            u8::from(opts.autoplay_tour), u8::from(opts.muted), u8::from(opts.preload), opts.dpr.as_str(),
        )
    }

    pub fn fapp_cover_url(&self, app_id: &str) -> String {
        format!("http://{}/s/{}/apps/{}/cover", self.addr, self.token, app_id.trim())
    }

    pub fn scene_url(&self, slug: &str, video_mode: bool, autoplay: bool, interaction: SceneInteractionMode) -> String {
        format!(
            "http://{}/s/{}/scene/{}?mode={}&autoplay={}&interaction={}",
            self.addr, self.token, sanitize_scene_slug(slug),
            if video_mode { "video" } else { "code" }, u8::from(autoplay), interaction.as_str(),
        )
    }

    pub fn scene_url_with_options(&self, slug: &str, video_mode: bool, opts: SceneRuntimeUrlOptions) -> String {
        format!(
            "http://{}/s/{}/scenes/{}?mode={}&autoplay={}&interaction={}&muted={}&preload={}&dpr={}",
            self.addr, self.token, sanitize_scene_slug(slug),
            if video_mode { "video" } else { "code" }, u8::from(opts.autoplay_tour),
            opts.mode.as_str(), u8::from(opts.muted), u8::from(opts.preload), opts.dpr.as_str(),
        )
    }

    pub fn register_dynamic_scene(&self, mut reg: DynamicSceneRegistration) {
        let slug = sanitize_scene_slug(&reg.slug);
        reg.slug = slug.clone();
        let html_sha256 = sha256_hex(reg.html_bundle.as_bytes());
        let mut map = self.state.scenes.write();
        if map.len() >= MAX_REGISTERED_SCENES && !map.contains_key(&slug)
            && let Some(evict_key) = map.keys().next().cloned()
        {
            map.remove(&evict_key);
        }
        map.insert(slug, RegisteredSceneEntry { reg, local_video_path: None, html_sha256 });
    }

    pub fn register_scene(&self, reg: DynamicSceneRegistration) { self.register_dynamic_scene(reg); }
    pub fn has_dynamic_scene(&self, slug: &str) -> bool { self.state.scenes.read().contains_key(&sanitize_scene_slug(slug)) }

    pub fn set_scene_local_video_path(&self, slug: &str, path: PathBuf) {
        if let Some(entry) = self.state.scenes.write().get_mut(&sanitize_scene_slug(slug)) {
            entry.local_video_path = Some(path);
        }
    }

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

async fn serve_video_stream(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, slug)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean = sanitize_scene_slug(&slug);
    let Some(video_path) = state.scenes.read().get(&clean).and_then(|e| e.local_video_path.clone()) else {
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
    let Some((reg, local_video_path, html_sha256)) = state
        .scenes
        .read()
        .get(&clean)
        .map(|e| (e.reg.clone(), e.local_video_path.clone(), e.html_sha256.clone()))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let mode_raw = query.mode.as_deref().map(str::trim);
    let want_video = mode_raw.is_some_and(|m| m.eq_ignore_ascii_case("video"));
    let autoplay = parse_bool_query(query.autoplay.as_deref(), true);
    let muted = parse_bool_query(query.muted.as_deref(), false);
    let preload = parse_bool_query(query.preload.as_deref(), false);
    let dpr = query.dpr.as_deref().map(SceneDprMode::parse_str).unwrap_or(SceneDprMode::Auto);
    state.observe_request_prefs(query.dpr.is_some().then_some(dpr), query.muted.is_some().then_some(muted), preload);
    let interaction_raw = query.interaction.as_deref().or_else(|| {
        mode_raw.filter(|m| m.eq_ignore_ascii_case("browse") || m.eq_ignore_ascii_case("explore"))
    });
    let interaction = interaction_raw.map(SceneInteractionMode::parse_str).unwrap_or(SceneInteractionMode::Browse);

    if want_video {
        let local_video_url = local_video_path.as_ref().map(|_| format!("/s/{}/video/{}", state.token, clean));
        if let Some(video_src) = local_video_url.or(reg.video_url.clone()) {
            let events_url = format!("/s/{}/events", state.token);
            let html = render_video_stage_html(&video_src, reg.cover_image_url.as_deref(), &reg.title, &events_url, &clean);
            let video_etag = format!("\"scene-video-{}\"", &sha256_hex(html.as_bytes())[..16]);
            if if_none_match_matches(&req_headers, &video_etag) {
                return not_modified_response(&video_etag, HTML_CACHE_CONTROL);
            }
            return security_headers_bytes_response(
                StatusCode::OK, "text/html; charset=utf-8", Bytes::from(html.into_bytes()),
                Some(SCENE_LOOPBACK_CSP), Some(&video_etag), Some(HTML_CACHE_CONTROL),
            );
        }
    }
    if reg.html_bundle.trim().is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }

    let cache_key = PreparedHtmlCacheKey {
        app_or_slug: format!("scene:{clean}"), slot: "scene", sha256: html_sha256.clone(),
        interaction, autoplay_tour: autoplay, muted, preload, dpr,
    };
    if let Some(cached) = state.response_cache.get_html(&cache_key) {
        return cached_html_response(cached, &req_headers);
    }
    if let Some(cached) = state.response_cache.get_html_disk(&cache_key, &state.token).await {
        return cached_html_response(cached, &req_headers);
    }

    let epoch = state.response_cache.cache_epoch();
    let want_disk = state.response_cache.has_disk_cache();
    let use_placeholder = want_disk
        && is_patchable_session_token(&state.token)
        && !reg.html_bundle.contains(PREPARED_TOKEN_PLACEHOLDER);
    let active_tok = if use_placeholder { PREPARED_TOKEN_PLACEHOLDER } else { state.token.as_str() };
    let events_url = format!("/s/{active_tok}/events");
    let vendor_url = format!("/s/{active_tok}/vendor/three@0.180.0/three.module.js");
    let etag = build_fapp_html_etag(
        "scene-html", &html_sha256, &epoch_etag_tag(&epoch), interaction, autoplay, muted, preload, dpr,
    );

    let session_tok = state.token.clone();
    let raw_bundle = reg.html_bundle;
    let out = if raw_bundle.len() >= HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES {
        let slug_bg = clean.clone();
        match tokio::task::spawn_blocking(move || {
            let html = prepare_scene_html_for_runtime_with_options(
                &raw_bundle, &vendor_url, &events_url, &slug_bg, autoplay, interaction, muted, preload, dpr,
            );
            finalize_prepared_html(html, &session_tok, use_placeholder, etag, SCENE_LOOPBACK_CSP.to_string())
        })
        .await
        {
            Ok(rendered) => rendered,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        let html = prepare_scene_html_for_runtime_with_options(
            &raw_bundle, &vendor_url, &events_url, &clean, autoplay, interaction, muted, preload, dpr,
        );
        finalize_prepared_html(html, &session_tok, use_placeholder, etag, SCENE_LOOPBACK_CSP.to_string())
    };
    state.response_cache.insert_html(cache_key.clone(), out.cached.clone());
    if let Some(tpl) = out.disk_template {
        let state_bg = Arc::clone(&state);
        let etag_bg = out.cached.etag.clone();
        state.spawn_background_disk_write(move || {
            state_bg.response_cache.put_html_disk_sync(
                &cache_key, &epoch, &etag_bg, &tpl.csp, &tpl.template_bytes, &tpl.token_offsets,
            );
        });
    }
    cached_html_response(out.cached, &req_headers)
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
        dpr_scale: payload.dpr_scale.filter(|v| v.is_finite() && *v > 0.0 && *v <= 8.0),
        capability: clean_cap,
        frame_ms: payload.frame_ms.filter(|v| v.is_finite() && *v >= 0.0 && *v <= 10_000.0),
        drs_scale: payload.drs_scale.filter(|v| v.is_finite() && *v > 0.0 && *v <= 4.0),
        governor_active: payload.governor_active,
    });
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::super::fapp_cache::{IMMUTABLE_ASSET_CACHE_CONTROL, parse_byte_range};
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
        assert_eq!(
            vr.headers().get(reqwest::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some(IMMUTABLE_ASSET_CACHE_CONTROL),
        );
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
        assert_eq!(client.post(&events_url).json(&serde_json::json!({"slug":"wave-garden","kind":"first_frame_ready","detail":"preload","fps":60,"dpr_scale":1.5,"capability":"passive_cinema","frame_ms":11.4,"drs_scale":0.85,"governor_active":true})).send().await.unwrap().status(), StatusCode::NO_CONTENT);
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.kind, SceneBridgeEventKind::FirstFrameReady);
        assert_eq!(ev.capability.as_deref(), Some("passive_cinema"));
        assert_eq!(ev.frame_ms, Some(11.4));
        assert_eq!(ev.drs_scale, Some(0.85));
        assert_eq!(ev.governor_active, Some(true));
    }
}
