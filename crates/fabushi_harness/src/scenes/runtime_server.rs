//! Sandboxed local loopback runtime server (`127.0.0.1:0` + 128-bit CSPRNG capability token)
//! hosting live HTML/Canvas/WebGL/WebGPU/Three.js scenes, verified offline `.fapp` bundles,
//! persistent AOT prepared-HTML caches, cached cover images, zero-copy Three.js r180 vendor
//! modules, local video streaming, and bridge telemetry.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use axum::Router;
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
use super::fapp_cache::{PreparedHtmlCacheKey, PreparedResponseCache, serve_three_vendor_file};
use super::fapp_serve::{
    FappHostBinding, FappRpcHandler, handle_fapp_rpc, serve_fapp_asset, serve_fapp_cover,
    serve_fapp_index,
};
use super::ram_stream::{
    BIDIRECTIONAL_PREHYDRATE_WINDOW, RamFappMountStore, RamMountedAppSummary, RamStreamMountSpec,
    RemoteFappArchiveFetcher, RemoteFappArchiveFetcherWithSha, RemoteFappMountRequest,
    schedule_fapp_aot_preprepare, schedule_ram_app_aot_preprepare,
};
use super::runtime_html::SceneInteractionMode;
use super::runtime_server_handlers::{ingest_bridge_event, serve_scene, serve_video_stream};
use super::sanitize_scene_slug;
use super::tour_bridge::SceneDprMode;
use super::vendor::prewarm_vendor_three_assets;

const MAX_REGISTERED_SCENES: usize = 128;
const MAX_CONCURRENT_AOT_PREPREPARE: usize = 2;

/// Dynamic HTML/Video scene registered into [`LocalSceneRuntimeServer`].
#[derive(Debug, Clone)]
pub struct DynamicSceneRegistration {
    pub slug: String,
    pub title: String,
    pub html_bundle: String,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
}

pub(super) struct RegisteredSceneEntry {
    pub(super) reg: DynamicSceneRegistration,
    pub(super) local_video_path: Option<PathBuf>,
    pub(super) html_sha256: String,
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
    pub(super) fn parse_str(raw: &str) -> Option<Self> {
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

fn encode_dpr_mode(dpr: SceneDprMode) -> u8 {
    match dpr { SceneDprMode::Auto => 0, SceneDprMode::Crisp => 1, SceneDprMode::Turbo => 2, SceneDprMode::Extreme => 3 }
}

fn decode_dpr_mode(code: u8) -> SceneDprMode {
    match code { 1 => SceneDprMode::Crisp, 2 => SceneDprMode::Turbo, 3 => SceneDprMode::Extreme, _ => SceneDprMode::Auto }
}

pub(super) struct RuntimeServerState {
    pub(super) token: String,
    pub(super) tokio_handle: tokio::runtime::Handle,
    pub(super) scenes: RwLock<HashMap<String, RegisteredSceneEntry>>,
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

    /// Spawns a fire-and-forget blocking L2 disk write tracked by `aot_active_count` on the
    /// retained Tokio handle so HTTP responses never block on `fsync` and off-Tokio calls never panic.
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
        self.tokio_handle.spawn_blocking(move || {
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
            tokio_handle: tokio::runtime::Handle::current(),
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
    pub fn tokio_handle(&self) -> tokio::runtime::Handle { self.state.tokio_handle.clone() }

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

    pub fn set_feed_sequence(&self, app_ids: &[&str]) {
        self.state.ram_store.set_feed_sequence(app_ids);
        if self.state.is_aot_preprepare_enabled() {
            for id in app_ids.iter().take(BIDIRECTIONAL_PREHYDRATE_WINDOW) {
                if let Some(ram_app) = self.state.ram_store.get(id) {
                    schedule_ram_app_aot_preprepare(Arc::clone(&self.state), ram_app);
                }
            }
        }
    }
    pub fn prewarm_bidirectional_window(&self, active_app_id: &str, swipe_dir: i8) -> Vec<String> {
        super::ram_stream_aot::resolve_and_prewarm_bidirectional_window(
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
    pub fn set_remote_fapp_archive_fetcher_with_sha(&self, fetcher: Option<RemoteFappArchiveFetcherWithSha>) {
        self.state.ram_store.set_archive_fetcher_with_sha(fetcher);
    }
    pub fn register_remote_fapp_hint(&self, app_id: &str, version: &str, expected_sha256: Option<&str>) {
        self.state.ram_store.register_remote_app_hint(app_id, version, expected_sha256);
    }
    pub fn register_remote_fapp_hints(&self, hints: &[(String, String, Option<String>)]) {
        self.state.ram_store.register_remote_app_hints(hints);
    }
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
