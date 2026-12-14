//! Unified Douyin-style Immersive Browse Stage & Code Scenes Runtime Host (`ScenesWorkspace`).
//!
//! Powered by a 3-slot pre-warmed Live View Recycler Pool (`prev / active / next`) across both
//! macOS native `EmbeddedWkWebView` and Linux/Windows `CefEngineSurface`:
//! - Instant `<16ms` vertical slide swaps with background first-frame pre-warming (`?preload=1&muted=1`)
//! - Strict monotonic `slide_gen` + `slug` event filtering (zero stale cross-slide frames ever)
//! - Zero-click keyboard ownership (`claim_first_responder()` on macOS, `CefEngineSurface` direct
//!   game input on Linux/Windows) so Arrow keys / WASD / Space ALWAYS drive the live game cleanly
//! - Unambiguous conflict-free feed switching (`PageUp`/`PageDown`, `[`/`]`, `Cmd/Ctrl + ↑/↓`,
//!   momentum-filtered wheel physics, and right-rail / bottom-dock wheel-swipe zones)
//! - Sleek full-bleed Cinema/Focus mode, adaptive DPR tier switcher + live FPS telemetry,
//!   auto-fading controls keycaps, and instant cover-art + shimmer handoff.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use bot_browser::engine::CefEngineHost;
#[cfg(not(target_os = "macos"))]
use bot_browser::engine::{EngineStatus, OpenTabOptions};
use fabushi_harness::scenes::{
    DynamicSceneRegistration, LocalSceneRuntimeServer, SceneBridgeEvent, SceneBridgeEventKind,
    SceneDprMode, SceneInteractionMode,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeScenePlaybackMode,
    CreateCodeSceneRequest, SceneEngagementResponse,
};
use gpui_telegram_proto::moderation_contracts::ModerationContentDomain;

use crate::components::bots::fapp_host::DesktopFappHost;
#[cfg(target_os = "macos")]
use crate::components::bots::macos_wkwebview::SceneSlotPresentation;
#[cfg(target_os = "macos")]
use crate::components::bots::{EmbeddedWkWebView, WkWebViewConfig, WkWebViewEvent};
use crate::components::ui::{pop_last_char, sanitize_paste_text};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::browser::engine_surface::CefEngineSurface;
use crate::views::browser::workspace::resolve_browser_tokio_handle;

use super::native_world_stage::{
    NativeWorldStage, distill_or_load_world_for_item_blocking, render_native_world_stage,
};
#[cfg(target_os = "macos")]
use super::pool::should_loading_finished_mark_warm_ready;
#[cfg(target_os = "macos")]
use super::pool::StageSlot;
use super::pool::{
    LiveStagePool, MAX_LIVE_POOL_SLOTS, NextSlotPrewarmStatus, PREWARM_RETRY_POLL_MS,
    PREWARM_STABILIZE_DELAY_MS, PooledSlotMeta, SCENE_FOCUS_JS, SCENE_RELEASE_WEBGL_JS,
    SCENE_SUSPEND_JS, SWIPE_TRANSITION_FRAME_MS, ScenePerfTier, SwipeSpringTransition,
    append_loopback_runtime_params, build_scene_resume_and_focus_js_with_tour,
    build_scene_set_dpr_js, build_scene_set_muted_js, cover_card_accent_colors,
    is_fps_gated_prewarm_eligible, should_reload_slot_on_plugin_installed,
};
use super::render_overlays::{
    format_scene_count, render_comments_drawer, render_immersive_author_avatar,
    render_publish_scene_modal,
};
use super::render_stage::{
    OutgoingSlideSnapshot, render_code_scene_status_overlay, render_douyin_bottom_caption_bar,
    render_empty_stage, render_expanded_caption_sheet, render_outgoing_swipe_snapshot,
    render_polymorphic_gpui_stage, resolve_stage_image_source,
};
use super::state::{
    ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload,
    MAX_CONCURRENT_CLOUD_PREFETCHES, PublishTargetMode, STARTER_THREE_SCENE_TEMPLATE,
    SceneInputField, ScenesWorkspaceState, TourPlaybackState,
};

#[inline]
const fn scene_perf_tier_to_dpr_mode(tier: ScenePerfTier) -> SceneDprMode {
    match tier {
        ScenePerfTier::Auto => SceneDprMode::Auto,
        ScenePerfTier::Turbo => SceneDprMode::Turbo,
        ScenePerfTier::Extreme => SceneDprMode::Extreme,
        ScenePerfTier::Crisp => SceneDprMode::Crisp,
    }
}

/// Last-resort safety fallback timeout (ms) for an active loopback page that never emits
/// `first_frame_ready` (e.g., a broken or non-bridge custom HTML bundle).
#[cfg(target_os = "macos")]
const ACTIVE_STAGE_READY_FALLBACK_MS: u64 = 20_000;

/// Resolved live WebView target for a swipe item.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveStageTarget {
    /// Loopback URL on `LocalSceneRuntimeServer` (`.fapp` UI plugin / 3D world / game / CodeScene).
    Loopback(String),
    /// Public HTTPS third-party web app/game rendered in an origin-isolated container.
    HostedWeb {
        app_id: String,
        url: String,
        origin: String,
    },
}

/// Cross-shell events emitted by [`ScenesWorkspace`] to `AppShell` (`shell_scenes.rs`).
#[derive(Debug, Clone)]
pub enum ScenesWorkspaceEvent {
    CloseToMoments,
    RefreshFeed {
        tab: CodeSceneFeedTab,
    },
    ToggleLike {
        item_id: String,
        payload: ImmersiveItemPayload,
    },
    ToggleBookmark {
        item_id: String,
        payload: ImmersiveItemPayload,
    },
    RecordView {
        scene_id: String,
    },
    LoadComments {
        scene_id: String,
    },
    SubmitComment {
        scene_id: String,
        body: String,
    },
    PublishScene(CreateCodeSceneRequest),
    PublishInteractivePlugin {
        input: fabushi_harness::apps::InteractivePackageInput,
        also_publish_to_market: bool,
    },
    PublishHostedWebGame {
        manifest: fabushi_harness::apps::FabushiAppManifestV1,
        also_publish_to_market: bool,
    },
    EnsureFappPluginInstalled {
        app_id: String,
        version: String,
        download_url: Option<String>,
        local_fapp_path: Option<String>,
        prefetch_only: bool,
    },
    FetchPluginCover {
        item_id: String,
        app_id: String,
    },
    FetchSceneBundle {
        scene_id: String,
        slug: String,
        title: String,
        video_url: Option<String>,
        cover_image_url: Option<String>,
    },
    OpenBotChat {
        actor_id: String,
        bot_id: Option<i64>,
        display_name: Option<String>,
    },
    OpenBook {
        creation_id: String,
    },
    LaunchGame {
        game_id: String,
    },
    ShareItemToChat {
        item_id: String,
        title: String,
        summary: String,
        url: Option<String>,
    },
    ReportItem {
        domain: ModerationContentDomain,
        target_id: String,
        title: String,
    },
    OpenExternalUrl(String),
    RequireAuth {
        zh_reason: &'static str,
        en_reason: &'static str,
    },
}

impl EventEmitter<ScenesWorkspaceEvent> for ScenesWorkspace {}

fn is_headless_test_env() -> bool {
    std::env::var("GPUI_TEST_HEADLESS").is_ok()
        || std::env::var("CI").is_ok()
        || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").is_ok()
}

/// Strips JS-mutable runtime query parameters (`interaction`, `mode`, `autoplay_tour`, `autoplay`,
/// `muted`, `preload`, `dpr`) from a stage URL so pool slot comparisons never reload a pre-warmed
/// slide on promotion (`preload=1 -> 0`), interaction takeover (`browse -> explore`), mute toggle,
/// or DPR tier switch, while still reloading on structural changes (`video=0/1`, path, or explicit
/// empty-URL reset from `reload_active_stage`).
pub(crate) fn canonical_stage_route_key(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((base, query)) = trimmed.split_once('?') else {
        return trimmed.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            !matches!(
                key.to_ascii_lowercase().as_str(),
                "interaction"
                    | "mode"
                    | "autoplay_tour"
                    | "autoplay"
                    | "muted"
                    | "preload"
                    | "dpr"
            )
        })
        .collect();
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

pub(crate) fn decode_image_bytes_to_render_image(raw: &[u8]) -> Option<Arc<RenderImage>> {
    let mut rgba = image::load_from_memory(raw).ok()?.into_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Unified "刷一刷" Interactive UI Plugin & 3D World Live Swipe Feed workspace.
pub struct ScenesWorkspace {
    pub state: ScenesWorkspaceState,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub is_authenticated: bool,
    pub externally_occluded: bool,
    pub popover_passthrough: bool,
    focus_handle: FocusHandle,
    fapp_host: Option<Arc<DesktopFappHost>>,
    installed_fapp_ids_cache: HashSet<String>,
    runtime_server: Option<Arc<LocalSceneRuntimeServer>>,
    runtime_server_starting: bool,
    loaded_stage_url: String,
    pending_focus_claim: bool,
    prewarm_generation: u64,
    prewarm_timer_gen: Option<u64>,
    prewarm_ready_for_gen: Option<u64>,
    active_ready_at: Option<Instant>,
    swipe_spring: SwipeSpringTransition,
    outgoing_slide_snapshot: Option<OutgoingSlideSnapshot>,
    pub(super) latest_stage_height_px: f32,
    pub(super) native_world_stage: NativeWorldStage,
    cover_image_cache: RefCell<HashMap<String, Option<Arc<RenderImage>>>>,
    fetching_cover_ids: HashSet<String>,
    #[cfg(target_os = "macos")]
    wk_pool: LiveStagePool<EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    wkwebview_freeze_image: Option<Arc<RenderImage>>,
    #[cfg(target_os = "macos")]
    latest_stage_bounds: Option<Bounds<Pixels>>,
    #[cfg(target_os = "macos")]
    native_sync_dirty: bool,
    #[cfg(target_os = "macos")]
    native_sync_scheduled: bool,
    #[cfg(target_os = "macos")]
    last_synced_show_native: Option<bool>,
    #[cfg(target_os = "macos")]
    force_reload_pending_item_id: Option<String>,
    #[cfg(not(target_os = "macos"))]
    cef_host: Option<Arc<CefEngineHost>>,
    cef_surface: Option<Entity<CefEngineSurface>>,
    #[cfg(not(target_os = "macos"))]
    cef_pool: LiveStagePool<u64>,
}

impl Drop for ScenesWorkspace {
    fn drop(&mut self) {
        self.native_world_stage.clear();
        #[cfg(target_os = "macos")]
        for mut handle in self.wk_pool.drain_all_handles() {
            handle.set_allow_first_responder(false);
            handle.force_set_media_suspended(true);
            handle.set_scene_presentation(SceneSlotPresentation::Parked);
            handle.destroy();
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(ref host) = self.cef_host {
            for tid in self.cef_pool.drain_all_handles() {
                host.close_tab(tid);
            }
        }
    }
}

impl Focusable for ScenesWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ScenesWorkspace {
    pub fn new(
        palette: TdesktopThemePalette,
        language_id: String,
        cef_host: Option<Arc<CefEngineHost>>,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(target_os = "macos")]
        let _ = cef_host;
        let mut ws = Self {
            state: ScenesWorkspaceState::new(),
            palette,
            language_id,
            is_authenticated: false,
            externally_occluded: false,
            popover_passthrough: false,
            focus_handle: cx.focus_handle(),
            fapp_host: None,
            installed_fapp_ids_cache: HashSet::new(),
            runtime_server: None,
            runtime_server_starting: false,
            loaded_stage_url: String::new(),
            pending_focus_claim: true,
            prewarm_generation: 1,
            prewarm_timer_gen: None,
            prewarm_ready_for_gen: None,
            active_ready_at: None,
            swipe_spring: SwipeSpringTransition::new(),
            outgoing_slide_snapshot: None,
            latest_stage_height_px: 640.0,
            native_world_stage: NativeWorldStage::new(),
            cover_image_cache: RefCell::new(HashMap::new()),
            fetching_cover_ids: HashSet::new(),
            #[cfg(target_os = "macos")]
            wk_pool: LiveStagePool::new(MAX_LIVE_POOL_SLOTS),
            #[cfg(target_os = "macos")]
            wkwebview_freeze_image: None,
            #[cfg(target_os = "macos")]
            latest_stage_bounds: None,
            #[cfg(target_os = "macos")]
            native_sync_dirty: true,
            #[cfg(target_os = "macos")]
            native_sync_scheduled: false,
            #[cfg(target_os = "macos")]
            last_synced_show_native: None,
            #[cfg(target_os = "macos")]
            force_reload_pending_item_id: None,
            #[cfg(not(target_os = "macos"))]
            cef_host,
            cef_surface: None,
            #[cfg(not(target_os = "macos"))]
            cef_pool: LiveStagePool::new(MAX_LIVE_POOL_SLOTS),
        };
        ws.ensure_runtime_server_started(cx);
        ws
    }

    fn refresh_installed_fapp_ids_cache(&mut self) {
        self.installed_fapp_ids_cache.clear();
        if let Some(ref host) = self.fapp_host {
            for rec in host.list_installed() {
                self.installed_fapp_ids_cache
                    .insert(rec.app_id.trim().to_ascii_lowercase());
            }
        }
        for item in &self.state.ui_plugins {
            if let ImmersiveItemPayload::UiPlugin {
                app_id,
                installed: true,
                ..
            } = &item.payload
            {
                self.installed_fapp_ids_cache
                    .insert(app_id.trim().to_ascii_lowercase());
            }
        }
    }

    #[inline]
    fn mark_native_sync_dirty(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.native_sync_dirty = true;
        }
    }

    /// Cancels any pending FPS-gated staggered neighbor prewarm window (called on every swipe,
    /// reload, or panel hide so rapid swiping dedicates 100% GPU/CPU strictly to the active slide).
    fn cancel_pending_prewarm(&mut self) {
        self.prewarm_generation = self.prewarm_generation.wrapping_add(1).max(1);
        self.prewarm_timer_gen = None;
        self.prewarm_ready_for_gen = None;
        self.active_ready_at = None;
    }

    #[inline]
    fn can_start_neighbor_prewarm(&self) -> bool {
        if self.state.native_engine_enabled {
            return false;
        }
        if self.prewarm_ready_for_gen != Some(self.prewarm_generation) {
            return false;
        }
        let elapsed_ms = self
            .active_ready_at
            .map_or(0, |t| t.elapsed().as_millis().min(u64::MAX as u128) as u64);
        is_fps_gated_prewarm_eligible(
            self.active_slot_is_warm_ready(),
            self.is_stage_occluded(),
            elapsed_ms,
            self.state.live_fps,
        )
    }

    /// Starts an FPS-gated adaptive stabilization timer once the active slide reaches True Visual
    /// Ready: waits at least `PREWARM_STABILIZE_DELAY_MS` (1200ms) and checks active FPS health
    /// (`>= 42 FPS`, with a `2500ms` upper fallback) before allowing `N+1` GPU prewarming.
    fn schedule_staggered_prewarm(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env()
            || self.state.native_engine_enabled
            || !self.active_slot_is_warm_ready()
            || self.is_stage_occluded()
        {
            return;
        }
        self.active_ready_at.get_or_insert_with(Instant::now);
        let target_gen = self.prewarm_generation;
        if self.prewarm_ready_for_gen == Some(target_gen)
            || self.prewarm_timer_gen == Some(target_gen)
        {
            return;
        }
        self.prewarm_timer_gen = Some(target_gen);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(std::time::Duration::from_millis(PREWARM_STABILIZE_DELAY_MS))
                .await;
            loop {
                let mut should_retry = false;
                let alive = weak
                    .update(app, |this, cx| {
                        if this.prewarm_generation != target_gen
                            || this.state.native_engine_enabled
                            || !this.active_slot_is_warm_ready()
                            || this.is_stage_occluded()
                        {
                            return;
                        }
                        let elapsed_ms = this.active_ready_at.map_or(PREWARM_STABILIZE_DELAY_MS, |t| {
                            t.elapsed().as_millis().min(u64::MAX as u128) as u64
                        });
                        if is_fps_gated_prewarm_eligible(
                            true,
                            false,
                            elapsed_ms,
                            this.state.live_fps,
                        ) {
                            this.prewarm_ready_for_gen = Some(target_gen);
                            this.mark_native_sync_dirty();
                            #[cfg(not(target_os = "macos"))]
                            this.prewarm_neighbor_cef_if_applicable(cx);
                            cx.notify();
                        } else {
                            should_retry = true;
                        }
                    })
                    .is_ok();
                if !alive || !should_retry {
                    break;
                }
                app.background_executor()
                    .timer(std::time::Duration::from_millis(PREWARM_RETRY_POLL_MS))
                    .await;
            }
        })
        .detach();
    }

    /// Captures the outgoing slide's live frame or cover before stepping to the next/prev slide
    /// so the 180ms 120Hz damped-spring compositor glides smoothly between cards.
    fn capture_outgoing_slide_snapshot(&self, cx: &App) -> Option<OutgoingSlideSnapshot> {
        let item = self.state.active_item()?;
        let (accent_rgb, glow_rgba) = cover_card_accent_colors(&item.id, item.is_playable_game());
        let image = if self.state.native_engine_enabled {
            self.native_world_stage
                .current_image()
                .map(ImageSource::Render)
                .or_else(|| self.resolve_item_cover_image(&item))
        } else {
            #[cfg(target_os = "macos")]
            {
                let _ = cx;
                self.wkwebview_freeze_image
                    .clone()
                    .map(ImageSource::Render)
                    .or_else(|| self.resolve_item_cover_image(&item))
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.cef_surface
                    .as_ref()
                    .and_then(|surf| surf.read(cx).rendered_image().cloned())
                    .map(ImageSource::Render)
                    .or_else(|| self.resolve_item_cover_image(&item))
            }
        };
        let icon_emoji = item.icon_emoji().to_string();
        Some(OutgoingSlideSnapshot {
            title: item.title,
            icon_emoji,
            accent_rgb,
            glow_rgba,
            image,
        })
    }

    /// Drives the 180ms 120Hz damped-spring vertical swipe transition, settling strictly to
    /// 0-FPS idle (async task exits completely) once finished or cancelled.
    fn begin_swipe_spring_transition(
        &mut self,
        dir: i8,
        outgoing: Option<OutgoingSlideSnapshot>,
        cx: &mut Context<Self>,
    ) {
        if dir == 0 || is_headless_test_env() {
            self.swipe_spring.cancel();
            self.outgoing_slide_snapshot = None;
            return;
        }
        self.outgoing_slide_snapshot = outgoing;
        let target_gen = self.swipe_spring.start(dir, self.latest_stage_height_px);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(SWIPE_TRANSITION_FRAME_MS))
                    .await;
                let mut keep_running = false;
                let alive = weak
                    .update(app, |this, cx| {
                        if this.swipe_spring.generation() != target_gen {
                            return;
                        }
                        if this.swipe_spring.sample_at(Instant::now()) {
                            keep_running = true;
                            cx.notify();
                        } else {
                            this.outgoing_slide_snapshot = None;
                            this.mark_native_sync_dirty();
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive || !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    /// Toggles between the local zero-WebView Native World Engine (`⚡ 原生引擎`) and the WebGL2
    /// Governor runtime so users can compare live FPS and `<5ms` boot latency side-by-side.
    pub fn toggle_native_engine_mode(&mut self, cx: &mut Context<Self>) {
        self.state.native_engine_enabled = !self.state.native_engine_enabled;
        self.swipe_spring.cancel();
        self.outgoing_slide_snapshot = None;
        if self.state.native_engine_enabled {
            self.cancel_pending_prewarm();
            self.suspend_active_scene_media();
            self.suspend_non_active_slots();
            self.hide_all_wk_pool_slots();
            self.load_active_item_into_native_world(cx);
        } else {
            self.native_world_stage.clear();
            self.state.native_boot_ms = None;
            self.loaded_stage_url.clear();
            self.pending_focus_claim = true;
            self.mark_native_sync_dirty();
            self.sync_active_stage(cx);
        }
        cx.notify();
    }

    fn load_active_item_into_native_world(&mut self, cx: &mut Context<Self>) {
        if !self.state.native_engine_enabled {
            return;
        }
        let Some(item) = self.state.active_item() else {
            self.native_world_stage.clear();
            return;
        };
        if self.native_world_stage.is_loaded_for(&item.id) {
            self.ensure_native_world_tick_loop(cx);
            return;
        }

        let cache_key = item
            .ui_plugin_app_id()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(item.id.as_str())
            .to_string();
        if let Ok(Some(tel)) = self.native_world_stage.open_cached_world(&item.id, &cache_key) {
            self.state.native_boot_ms = Some(tel.boot_latency_ms);
            self.state.scene_ready = true;
            self.state.stage_loading = false;
            self.state.stage_error = None;
            self.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
            self.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
            self.state.live_drs_scale = Some(tel.drs_scale);
            self.ensure_native_world_tick_loop(cx);
            cx.notify();
            return;
        }

        let installed_dir = item
            .ui_plugin_app_id()
            .and_then(|aid| self.fapp_host.as_ref()?.installer_arc().active_slot_dir(aid).ok());
        let local_fapp_path = match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                local_fapp_path: Some(raw),
                ..
            } => {
                let candidate = PathBuf::from(raw);
                if candidate.is_file() {
                    Some(candidate)
                } else {
                    None
                }
            }
            _ => None,
        };
        let fallback_html = STARTER_THREE_SCENE_TEMPLATE.to_string();
        let store = self.native_world_stage.store_arc();
        let item_id = item.id.clone();
        let slug = item.stage_slug();
        let title = item.title.clone();
        let expected_slide_gen = self.state.active_slide_gen;
        self.state.stage_loading = true;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = app
                .background_executor()
                .spawn(async move {
                    distill_or_load_world_for_item_blocking(
                        store,
                        cache_key,
                        slug,
                        title,
                        installed_dir,
                        local_fapp_path,
                        fallback_html,
                    )
                })
                .await;
            let _ = weak.update(app, |this, cx| {
                if !this.state.native_engine_enabled
                    || this.state.active_slide_gen != expected_slide_gen
                {
                    return;
                }
                match result {
                    Ok((archive, profile, boot_ms)) => {
                        let tel = this.native_world_stage.open_from_distilled_archive(
                            &item_id, archive, profile, boot_ms,
                        );
                        this.state.native_boot_ms = Some(tel.boot_latency_ms);
                        this.state.scene_ready = true;
                        this.state.stage_loading = false;
                        this.state.stage_error = None;
                        this.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
                        this.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
                        this.state.live_drs_scale = Some(tel.drs_scale);
                        this.ensure_native_world_tick_loop(cx);
                    }
                    Err(err) => {
                        this.state.stage_loading = false;
                        this.native_world_stage.set_loading_error(&item_id, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ensure_native_world_tick_loop(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env()
            || !self.state.native_engine_enabled
            || !self
                .native_world_stage
                .should_keep_ticking(self.state.is_paused, self.is_stage_occluded())
        {
            return;
        }
        let target_gen = self.native_world_stage.session_gen();
        if !self.native_world_stage.mark_tick_loop_active(target_gen) {
            return;
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(SWIPE_TRANSITION_FRAME_MS))
                    .await;
                let mut keep_running = false;
                let alive = weak
                    .update(app, |this, cx| {
                        if !this.state.native_engine_enabled
                            || this.native_world_stage.session_gen() != target_gen
                            || !this
                                .native_world_stage
                                .should_keep_ticking(this.state.is_paused, this.is_stage_occluded())
                        {
                            this.native_world_stage.clear_tick_loop_if(target_gen);
                            return;
                        }
                        if let Some(tel) = this.native_world_stage.step_120hz_tick() {
                            this.state.live_fps =
                                Some(tel.estimated_fps.round().max(1.0) as u32);
                            this.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
                            this.state.live_drs_scale = Some(tel.drs_scale);
                            cx.notify();
                        }
                        keep_running = true;
                    })
                    .is_ok();
                if !alive || !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn handle_native_world_pointer_down(
        &mut self,
        x: f32,
        y: f32,
        secondary: bool,
        cx: &mut Context<Self>,
    ) {
        self.swipe_spring.cancel();
        self.outgoing_slide_snapshot = None;
        self.native_world_stage.handle_pointer_down(x, y, secondary);
        self.state.apply_auto_takeover();
        self.state.keycaps_visible = false;
        cx.notify();
    }

    pub(super) fn handle_native_world_pointer_move(
        &mut self,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(tel) = self.native_world_stage.handle_pointer_move(x, y) {
            self.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
            self.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
            self.state.live_drs_scale = Some(tel.drs_scale);
            cx.notify();
        }
    }

    pub(super) fn handle_native_world_pointer_up(&mut self, cx: &mut Context<Self>) {
        if let Some(tel) = self.native_world_stage.handle_pointer_up() {
            self.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
            self.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
            self.state.live_drs_scale = Some(tel.drs_scale);
            cx.notify();
        }
    }

    pub(super) fn handle_native_world_zoom(&mut self, delta_lines: f32, cx: &mut Context<Self>) {
        if let Some(tel) = self.native_world_stage.handle_zoom_wheel(delta_lines) {
            self.state.apply_auto_takeover();
            self.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
            self.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
            self.state.live_drs_scale = Some(tel.drs_scale);
            cx.notify();
        }
    }

    pub fn reset_native_world_camera(&mut self, cx: &mut Context<Self>) {
        if let Some(tel) = self.native_world_stage.reset_camera() {
            self.state.interaction_mode = SceneInteractionMode::Browse;
            self.state.tour_state = TourPlaybackState::Playing;
            self.state.is_paused = false;
            self.state.live_fps = Some(tel.estimated_fps.round().max(1.0) as u32);
            self.state.live_frame_ms = Some(tel.render_us as f32 / 1000.0);
            self.ensure_native_world_tick_loop(cx);
            cx.notify();
        }
    }

    /// Attaches the Desktop `.fapp` host so `LocalSceneRuntimeServer` serves verified multi-file
    /// `.fapp` packages and `fabushi.host.v1` JSON-RPCs directly on loopback (macOS + Linux/Windows).
    pub fn set_fapp_host(&mut self, host: Arc<DesktopFappHost>, cx: &mut Context<Self>) {
        if let Some(ref srv) = self.runtime_server {
            srv.set_fapp_host(host.installer_arc(), Some(host.rpc_handler()));
            srv.set_ram_verification_policy(host.verification_policy());
        }
        self.fapp_host = Some(host);
        self.refresh_installed_fapp_ids_cache();
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette, cx: &mut Context<Self>) {
        self.palette = palette;
        cx.notify();
    }

    pub fn set_language(&mut self, lang: String, cx: &mut Context<Self>) {
        if self.language_id != lang {
            self.language_id = lang;
            cx.notify();
        }
    }

    pub fn set_authenticated(&mut self, is_authenticated: bool) {
        self.is_authenticated = is_authenticated;
    }

    // -------------------------------------------------------------------------
    // Keyboard & Focus Ownership (AppShell Integration)
    // -------------------------------------------------------------------------

    /// Returns `true` on macOS when an unoccluded, visually-ready active `WKWebView` inside Swipe
    /// Feed should retain AppKit `NSWindow.firstResponder` so arrow keys, WASD, and Space drive
    /// the game directly. Returns `false` while Native World Engine is active, while a swipe
    /// transition is animating, or while a cold active slide is still `Prewarming`.
    pub fn should_native_webview_own_keyboard(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            if self.state.native_engine_enabled
                || self.swipe_spring.is_active()
                || self.is_stage_occluded()
                || self.popover_passthrough
                || self.state.active_input != SceneInputField::None
                || self.state.stage_error.is_some()
            {
                return false;
            }
            self.state.active_item().is_some_and(|item| {
                self.wk_pool.get(&item.id).is_some_and(|slot| {
                    slot.meta.warm_ready && !slot.is_prewarming && !slot.handle.is_hidden()
                })
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Returns `true` on Linux/Windows when the live `CefEngineSurface` holds GPUI focus without
    /// any occluding overlay or modal text input.
    pub fn is_live_cef_stage_focused(&self, window: &Window, cx: &App) -> bool {
        #[cfg(not(target_os = "macos"))]
        {
            if self.state.native_engine_enabled
                || self.is_stage_occluded()
                || self.state.active_input != SceneInputField::None
                || self.state.stage_error.is_some()
            {
                return false;
            }
            self.cef_surface
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (window, cx);
            false
        }
    }

    /// Returns the GPUI `FocusHandle` that `AppShell::render()` should keep focused while
    /// `ActiveWorkspacePanel::Scenes` is active:
    /// - Linux/Windows live game/scene: `CefEngineSurface`'s focus handle (zero-click gameplay!)
    /// - Native World Engine / Modals / Drawers / Loading / macOS GPUI fallback: `ScenesWorkspace`'s handle.
    pub fn preferred_focus_handle(&self, cx: &App) -> FocusHandle {
        #[cfg(not(target_os = "macos"))]
        {
            if !self.state.native_engine_enabled
                && !self.is_stage_occluded()
                && self.state.active_input == SceneInputField::None
                && self.state.stage_error.is_none()
                && self
                    .state
                    .active_item()
                    .is_some_and(|it| it.uses_live_webview())
            {
                if let Some(ref surf) = self.cef_surface {
                    return surf.read(cx).focus_handle(cx);
                }
            }
        }
        #[cfg(target_os = "macos")]
        let _ = cx;
        self.focus_handle.clone()
    }

    /// Immediately claims OS/GPUI keyboard focus for the active live game/3D stage and nudges
    /// inner `window` + `<canvas>` focus.
    pub fn focus_active_stage_surface(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.pending_focus_claim = true;
        if self.is_stage_occluded() || self.state.active_input != SceneInputField::None {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = window;
            if let Some(active) = self.state.active_item() {
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    if slot.meta.warm_ready && !slot.is_prewarming && !slot.handle.is_hidden() {
                        slot.handle.set_allow_first_responder(true);
                        slot.handle.claim_first_responder();
                        slot.handle.evaluate_js(SCENE_FOCUS_JS);
                        self.pending_focus_claim = false;
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let (Some(win), Some(surf)) = (window, self.cef_surface.as_ref()) {
                surf.read(cx).focus_handle(cx).focus(win);
                self.pending_focus_claim = false;
            }
            self.eval_scene_js(SCENE_FOCUS_JS);
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Unified UI Plugin Feed Synchronization
    // -------------------------------------------------------------------------

    pub fn set_ui_plugins(&mut self, items: Vec<ImmersiveFeedItem>, cx: &mut Context<Self>) {
        let had_active = self.state.active_item().is_some();
        self.state.set_ui_plugins(items);
        self.refresh_installed_fapp_ids_cache();
        if !had_active && self.state.active_item().is_some() {
            self.state.reset_active_item_playback_flags();
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn focus_plugin_or_item(&mut self, target_id: &str, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        if self.state.focus_by_id_or_app_id(target_id) {
            self.transition_to_current_slide(cx);
        }
    }

    pub fn set_plugin_download_progress(
        &mut self,
        app_id: &str,
        status: String,
        cx: &mut Context<Self>,
    ) {
        self.state
            .plugin_download_status
            .insert(app_id.to_string(), status);
        cx.notify();
    }

    pub fn runtime_server_arc(&self) -> Option<Arc<LocalSceneRuntimeServer>> {
        self.runtime_server.clone()
    }

    pub fn on_plugin_ram_mounted(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.state.mark_plugin_ram_mounted(app_id);
        let active_item = self.state.active_item();
        let is_active = active_item
            .as_ref()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
            .unwrap_or(false);
        if is_active {
            self.state.stage_error = None;
            self.loaded_stage_url.clear();
            self.pending_focus_claim = true;
            self.mark_native_sync_dirty();
            self.sync_active_stage(cx);
        } else {
            // A background neighbor (`N+1`/`N+2`/`N+3`) finished zero-disk RAM mounting:
            // mark native sync dirty so if the 500ms stabilization timer has already elapsed,
            // `N+1` starts prewarming cleanly; always keep the pure-network cloud pipeline full!
            if self.can_start_neighbor_prewarm() {
                self.mark_native_sync_dirty();
                self.prewarm_neighbor_cef_if_applicable(cx);
            }
            self.schedule_background_cloud_prefetches(cx);
        }
        cx.notify();
    }

    pub fn on_plugin_installed(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.state.mark_plugin_installed(app_id);
        self.installed_fapp_ids_cache
            .insert(app_id.trim().to_ascii_lowercase());
        let active_item = self.state.active_item();
        let is_active = active_item
            .as_ref()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
            .unwrap_or(false);
        if is_active {
            let needs_reload = active_item.as_ref().is_none_or(|item| {
                #[cfg(target_os = "macos")]
                {
                    self.wk_pool.get(&item.id).is_none_or(|slot| {
                        should_reload_slot_on_plugin_installed(slot.meta.warm_ready, &slot.meta.url)
                    })
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.cef_pool.get(&item.id).is_none_or(|slot| {
                        should_reload_slot_on_plugin_installed(slot.meta.warm_ready, &slot.meta.url)
                    })
                }
            });
            if needs_reload {
                self.state.stage_error = None;
                self.loaded_stage_url.clear();
                self.pending_focus_claim = true;
                self.mark_native_sync_dirty();
                self.sync_active_stage(cx);
            }
        } else {
            if self.can_start_neighbor_prewarm() {
                self.mark_native_sync_dirty();
                self.prewarm_neighbor_cef_if_applicable(cx);
            }
            self.schedule_background_cloud_prefetches(cx);
        }
        cx.notify();
    }

    pub fn on_plugin_install_failed(
        &mut self,
        app_id: &str,
        err: String,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.downloading_plugin_ids.remove(app_id);
        self.state.plugin_download_status.remove(app_id);
        let is_active = self
            .state
            .active_item()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
            .unwrap_or(false);
        if !prefetch_only && is_active {
            // If an older version is already cached persistently in `~/.fabushi/apps/`, fall back
            // cleanly to offline cached playback rather than blocking the user on a cloud error.
            if self.is_fapp_installed_locally(app_id) {
                self.state.mark_plugin_installed(app_id);
                self.state.stage_error = None;
                self.loaded_stage_url.clear();
                self.pending_focus_claim = true;
                self.mark_native_sync_dirty();
                self.sync_active_stage(cx);
            } else {
                self.state.stage_loading = false;
                self.state.stage_error = Some(err);
                self.hide_all_wk_pool_slots();
            }
        } else {
            self.schedule_background_cloud_prefetches(cx);
        }
        cx.notify();
    }

    /// Receives an asynchronously fetched and off-thread-decoded cover thumbnail (either local
    /// installed `.fapp` asset or remote `/api/v1/fabushi/apps/packages/{app_id}/cover`).
    pub fn on_plugin_cover_loaded(
        &mut self,
        item_id: &str,
        decoded: Option<Arc<RenderImage>>,
        cache_result: bool,
        cx: &mut Context<Self>,
    ) {
        self.fetching_cover_ids.remove(item_id);
        let has_img = decoded.is_some();
        if has_img || cache_result {
            self.insert_cover_cache_entry(item_id, decoded);
        }
        if has_img && self.state.active_item().is_some_and(|it| it.id == item_id) {
            cx.notify();
        }
    }

    pub fn on_interactive_plugin_published(
        &mut self,
        app_id: &str,
        cx: &mut Context<Self>,
    ) {
        let was_occluded = self.is_stage_occluded();
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.reset_keeping_identity();
        self.state.publish_modal_open = false;
        self.state.active_input = SceneInputField::None;
        self.refresh_installed_fapp_ids_cache();
        self.cancel_pending_prewarm();
        let _ = self.state.focus_by_id_or_app_id(app_id);
        self.loaded_stage_url.clear();
        self.pending_focus_claim = true;
        self.mark_native_sync_dirty();
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn set_external_moments_items(
        &mut self,
        items: Vec<ImmersiveFeedItem>,
        cx: &mut Context<Self>,
    ) {
        self.state.set_external_items(items);
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn set_available_publish_identities(
        &mut self,
        identities: Vec<ImmersiveAuthorInfo>,
        active_actor_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .set_publish_identities(identities, active_actor_id.as_deref());
        cx.notify();
    }

    pub fn set_bot_avatar_resolver_entries(
        &mut self,
        bots: Vec<ImmersiveAuthorInfo>,
        cx: &mut Context<Self>,
    ) {
        self.state.set_bot_avatar_entries(bots);
        cx.notify();
    }

    pub fn set_filter_and_focus(
        &mut self,
        filter: ImmersiveFeedFilter,
        focus_item_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.suspend_active_scene_media();
        self.state.set_filter(filter, focus_item_id.as_deref());
        self.transition_to_current_slide(cx);
    }

    pub fn current_code_scenes(&self) -> Vec<CodeSceneDto> {
        self.state.all_scenes.clone()
    }

    pub fn open_publish_modal_for_actor(
        &mut self,
        actor_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(aid) = actor_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(ident) = self
                .state
                .available_publish_identities
                .iter()
                .find(|i| i.actor_id == aid)
                .cloned()
            {
                self.state.publish_draft.select_identity(&ident);
            }
        }
        self.open_publish_modal(cx);
    }

    // -------------------------------------------------------------------------
    // Occlusion, Pool Status & Native WebView Lifecycle
    // -------------------------------------------------------------------------

    pub fn is_stage_occluded(&self) -> bool {
        self.externally_occluded
            || self.state.comments_drawer_open
            || self.state.publish_modal_open
            || self.state.caption_expanded
    }

    fn active_slot_is_warm_ready(&self) -> bool {
        if self.state.scene_ready {
            return true;
        }
        let Some(item) = self.state.active_item() else {
            return false;
        };
        #[cfg(target_os = "macos")]
        {
            self.wk_pool.is_warm_ready(&item.id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.cef_pool.is_warm_ready(&item.id)
        }
    }

    fn next_slot_prewarm_status(&self) -> NextSlotPrewarmStatus {
        let (_, Some(next)) = self.state.neighbor_items() else {
            return NextSlotPrewarmStatus::Idle;
        };
        #[cfg(target_os = "macos")]
        {
            if self.wk_pool.is_warm_ready(&next.id) {
                NextSlotPrewarmStatus::Ready
            } else if self.wk_pool.is_slot_prewarming(&next.id) {
                NextSlotPrewarmStatus::Prewarming
            } else {
                NextSlotPrewarmStatus::Idle
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.cef_pool.is_warm_ready(&next.id) {
                NextSlotPrewarmStatus::Ready
            } else if self.cef_pool.is_slot_prewarming(&next.id) {
                NextSlotPrewarmStatus::Prewarming
            } else {
                NextSlotPrewarmStatus::Idle
            }
        }
    }

    fn should_display_native_webview(&self) -> bool {
        !self.state.native_engine_enabled
            && !self.is_stage_occluded()
            && self.state.stage_error.is_none()
            && self.active_stage_target().is_some()
    }

    fn hide_all_wk_pool_slots(&mut self) {
        #[cfg(target_os = "macos")]
        {
            for slot in self.wk_pool.iter_mut() {
                slot.is_prewarming = false;
                slot.handle.set_allow_first_responder(false);
                slot.handle.force_set_media_suspended(true);
                slot.handle.set_scene_presentation(SceneSlotPresentation::Parked);
            }
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_allow_first_responder(false);
                handle.force_set_media_suspended(true);
                handle.set_scene_presentation(SceneSlotPresentation::Parked);
            });
            self.native_sync_dirty = true;
        }
    }

    pub fn set_externally_occluded(
        &mut self,
        occluded: bool,
        popover_passthrough: bool,
        cx: &mut Context<Self>,
    ) {
        let was_occluded = self.is_stage_occluded();
        self.externally_occluded = occluded;
        self.popover_passthrough = popover_passthrough;
        let now_occluded = self.is_stage_occluded();
        if now_occluded {
            self.cancel_pending_prewarm();
            self.native_world_stage.bump_session_gen();
        }
        self.apply_native_occlusion_transition(was_occluded, now_occluded, popover_passthrough);
        if !now_occluded {
            if self.state.native_engine_enabled {
                self.ensure_native_world_tick_loop(cx);
            } else if self.active_slot_is_warm_ready() {
                self.schedule_staggered_prewarm(cx);
            }
        }
        cx.notify();
    }

    fn apply_native_occlusion_transition(
        &mut self,
        was_occluded: bool,
        now_occluded: bool,
        popover_passthrough: bool,
    ) {
        if now_occluded {
            self.cancel_pending_prewarm();
        }
        #[cfg(target_os = "macos")]
        {
            let active_item = self.state.active_item();
            let active_id = active_item.as_ref().map(|it| it.id.clone());
            let auto_tour = active_item
                .as_ref()
                .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
            let show_active = !now_occluded
                && !self.state.native_engine_enabled
                && !self.swipe_spring.is_active()
                && self.state.stage_error.is_none()
                && self.active_stage_target().is_some()
                && self.active_slot_is_warm_ready();
            let stage_bounds = self.latest_stage_bounds;
            let is_muted = self.state.is_muted;
            let dpr_param = self.state.perf_tier.as_dpr_param();
            let allow_input = !popover_passthrough && self.state.active_input == SceneInputField::None;

            for slot in self.wk_pool.iter_mut() {
                let is_active = active_id.as_deref() == Some(slot.meta.item_id.as_str());
                if now_occluded || self.state.native_engine_enabled {
                    if is_active
                        && !was_occluded
                        && !self.state.native_engine_enabled
                        && slot.meta.warm_ready
                        && !slot.is_prewarming
                        && !slot.handle.is_hidden()
                    {
                        let _ = slot.handle.request_bgra_snapshot();
                    }
                    slot.is_prewarming = false;
                    slot.handle.set_popover_passthrough(popover_passthrough);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle.set_scene_presentation(SceneSlotPresentation::Parked);
                } else if is_active && show_active {
                    slot.handle.set_popover_passthrough(popover_passthrough);
                    if let Some(bounds) = stage_bounds {
                        slot.is_prewarming = false;
                        slot.handle
                            .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                        slot.handle.force_set_media_suspended(is_muted);
                        slot.handle.set_allow_first_responder(allow_input);
                        if allow_input {
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        }
                        if was_occluded {
                            let resume_js =
                                build_scene_resume_and_focus_js_with_tour(is_muted, dpr_param, auto_tour);
                            slot.handle.evaluate_js(&resume_js);
                        }
                    } else {
                        self.pending_focus_claim = true;
                    }
                } else {
                    slot.is_prewarming = false;
                    slot.handle.set_popover_passthrough(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle.set_scene_presentation(SceneSlotPresentation::Parked);
                }
            }
            self.native_sync_dirty = true;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (was_occluded, now_occluded, popover_passthrough);
    }

    fn suspend_active_scene_media(&self) {
        self.eval_scene_js(SCENE_SUSPEND_JS);
    }

    fn suspend_non_active_slots(&mut self) {
        let active_id = self.state.active_item().map(|it| it.id);
        #[cfg(target_os = "macos")]
        {
            for slot in self.wk_pool.iter_mut() {
                if active_id.as_deref() != Some(slot.meta.item_id.as_str()) {
                    if !slot.meta.preloaded_paused {
                        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                        slot.meta.preloaded_paused = true;
                    }
                    slot.is_prewarming = false;
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle.set_scene_presentation(SceneSlotPresentation::Parked);
                }
            }
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_allow_first_responder(false);
                handle.force_set_media_suspended(true);
                handle.set_scene_presentation(SceneSlotPresentation::Parked);
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(host) = self.cef_host.clone() {
                for slot in self.cef_pool.iter_mut() {
                    if active_id.as_deref() != Some(slot.meta.item_id.as_str())
                        && !slot.meta.preloaded_paused
                    {
                        Self::eval_js_on_cef_tab(Arc::clone(&host), slot.handle, SCENE_SUSPEND_JS);
                        slot.meta.preloaded_paused = true;
                        slot.is_prewarming = false;
                        host.sleep_pooled_tab(slot.handle);
                    }
                }
            }
        }
    }

    pub fn hide_native_surfaces(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_prewarm();
        self.swipe_spring.cancel();
        self.outgoing_slide_snapshot = None;
        self.native_world_stage.bump_session_gen();
        self.suspend_active_scene_media();
        #[cfg(target_os = "macos")]
        {
            for slot in self.wk_pool.iter_mut() {
                slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                slot.meta.preloaded_paused = true;
                slot.is_prewarming = false;
                slot.handle.set_allow_first_responder(false);
                slot.handle.force_set_media_suspended(true);
                slot.handle.set_scene_presentation(SceneSlotPresentation::Parked);
            }
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_allow_first_responder(false);
                handle.force_set_media_suspended(true);
                handle.set_scene_presentation(SceneSlotPresentation::Parked);
            });
            self.native_sync_dirty = true;
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(host) = self.cef_host.clone() {
                for slot in self.cef_pool.iter_mut() {
                    Self::eval_js_on_cef_tab(Arc::clone(&host), slot.handle, SCENE_SUSPEND_JS);
                    slot.meta.preloaded_paused = true;
                    slot.is_prewarming = false;
                    host.sleep_pooled_tab(slot.handle);
                }
            }
        }
        cx.notify();
    }

    pub fn on_panel_shown(&mut self, cx: &mut Context<Self>) {
        self.externally_occluded = false;
        self.pending_focus_claim = true;
        self.ensure_runtime_server_started(cx);
        if self.state.native_engine_enabled {
            self.hide_all_wk_pool_slots();
            self.load_active_item_into_native_world(cx);
            cx.notify();
            return;
        }
        self.mark_native_sync_dirty();
        let active_item = self.state.active_item();
        let auto_tour = active_item
            .as_ref()
            .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
        let resume_js = build_scene_resume_and_focus_js_with_tour(
            self.state.is_muted,
            self.state.perf_tier.as_dpr_param(),
            auto_tour,
        );
        #[cfg(target_os = "macos")]
        if let Some(ref active) = active_item {
            let occluded = self.is_stage_occluded();
            let is_muted = self.state.is_muted;
            let allow_input =
                !self.popover_passthrough && self.state.active_input == SceneInputField::None;
            if let (false, Some(bounds)) = (occluded, self.latest_stage_bounds) {
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    if slot.meta.warm_ready {
                        slot.meta.preloaded_paused = false;
                        slot.is_prewarming = false;
                        slot.handle
                            .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                        slot.handle.force_set_media_suspended(is_muted);
                        slot.handle.set_allow_first_responder(allow_input);
                        if allow_input {
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        }
                        slot.handle.evaluate_js(&resume_js);
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.eval_scene_js(&resume_js);
        }
        self.sync_active_stage(cx);
        if self.active_slot_is_warm_ready() {
            self.schedule_staggered_prewarm(cx);
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Local Loopback Runtime Server & Pending Dynamic Bundle Buffering
    // -------------------------------------------------------------------------

    fn ensure_runtime_server_started(&mut self, cx: &mut Context<Self>) {
        if self.runtime_server.is_some() || self.runtime_server_starting {
            return;
        }
        self.runtime_server_starting = true;
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let started = handle.spawn(LocalSceneRuntimeServer::start()).await;
            let Ok(Ok(server)) = started else {
                let err_msg = match started {
                    Ok(Err(e)) => e,
                    Err(e) => format!("runtime task failed: {e}"),
                    Ok(Ok(_)) => unreachable!(),
                };
                let _ = weak.update(app, |this, cx| {
                    this.runtime_server_starting = false;
                    this.state.stage_error = Some(err_msg);
                    cx.notify();
                });
                return;
            };
            let server_arc = Arc::new(server);
            let mut events_rx = server_arc.subscribe_events();
            let weak_events = weak.clone();
            let registered = weak
                .update(app, |this, cx| {
                    this.runtime_server_starting = false;
                    if let Some(ref fapp_host) = this.fapp_host {
                        server_arc.set_fapp_host(
                            fapp_host.installer_arc(),
                            Some(fapp_host.rpc_handler()),
                        );
                        server_arc.set_ram_verification_policy(fapp_host.verification_policy());
                    }
                    server_arc.set_scene_disk_cache(
                        fabushi_harness::scenes::SceneDiskCache::open_default(),
                    );
                    server_arc.set_active_dpr_mode(scene_perf_tier_to_dpr_mode(this.state.perf_tier));
                    server_arc.set_world_engine_store(this.native_world_stage.store_arc());
                    // Flush all bundles that arrived while the server was starting (zero drops!).
                    for (scene_id, entry) in this.state.drain_pending_dynamic_bundles() {
                        server_arc.register_dynamic_scene(entry);
                        this.state.hydrated_bundle_ids.insert(scene_id);
                    }
                    this.runtime_server = Some(Arc::clone(&server_arc));
                    this.sync_ram_pinned_window();
                    this.sync_active_stage(cx);
                    cx.notify();
                })
                .is_ok();
            if !registered {
                return;
            }
            loop {
                match events_rx.recv().await {
                    Ok(ev) => {
                        let alive = weak_events
                            .update(app, |this, cx| {
                                this.handle_scene_bridge_event(ev, cx);
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    /// Strict slug-filtered bridge event handler:
    /// - Background pre-warmed slides (`N+1` / `N-1`) mark their pool slot `warm_ready = true`
    ///   ONLY on True Visual Ready (`FirstFrameReady`) and immediately park at ~0% CPU/GPU/audio
    ///   without ever mutating the active slide's HUD.
    /// - Late events from outgoing slides are dropped cleanly (zero cross-slide contamination).
    /// - Steady-state `TourStateChanged` telemetry suppresses redundant `cx.notify()` redraws when
    ///   displayed FPS bucket, frame-time bucket, DRS scale, and tour state are unchanged.
    fn handle_scene_bridge_event(&mut self, ev: SceneBridgeEvent, cx: &mut Context<Self>) {
        let ev_slug = ev.slug.trim().to_ascii_lowercase();
        let active_item = self.state.active_item();
        let active_slug = active_item.as_ref().map(ImmersiveFeedItem::stage_slug);
        let active_app_id = active_item
            .as_ref()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.trim().to_ascii_lowercase()));
        let matches_active = ev_slug.is_empty()
            || active_slug.as_deref() == Some(ev_slug.as_str())
            || active_app_id.as_deref() == Some(ev_slug.as_str());

        // Background pre-warm slot completion: ONLY True Visual Ready (`FirstFrameReady`) marks a
        // background slot `warm_ready` and transitions `Prewarming -> Parked`.
        if !matches_active {
            if ev.kind == SceneBridgeEventKind::FirstFrameReady {
                let mut marked_any = false;
                #[cfg(target_os = "macos")]
                if let Some(marked_id) = self.wk_pool.mark_warm_ready_by_key(&ev_slug) {
                    let stage_bounds = self.latest_stage_bounds;
                    if let Some(slot) = self.wk_pool.get_mut(&marked_id) {
                        slot.meta.preloaded_paused = true;
                        slot.is_prewarming = false;
                        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                        slot.handle.set_allow_first_responder(false);
                        slot.handle.force_set_media_suspended(true);
                        if let Some(bounds) = stage_bounds {
                            slot.handle
                                .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
                        } else {
                            slot.handle
                                .set_scene_presentation(SceneSlotPresentation::Parked);
                        }
                    }
                    marked_any = true;
                }
                #[cfg(not(target_os = "macos"))]
                if let Some(marked_id) = self.cef_pool.mark_warm_ready_by_key(&ev_slug) {
                    if let Some(slot) = self.cef_pool.get_mut(&marked_id) {
                        slot.meta.preloaded_paused = true;
                        slot.is_prewarming = false;
                        if let Some(ref host) = self.cef_host {
                            Self::eval_js_on_cef_tab(
                                Arc::clone(host),
                                slot.handle,
                                SCENE_SUSPEND_JS,
                            );
                            host.sleep_pooled_tab(slot.handle);
                        }
                    }
                    marked_any = true;
                }
                if marked_any {
                    cx.notify();
                }
            }
            return;
        }

        if self.state.native_engine_enabled {
            return;
        }

        let before_fp = self.state.telemetry_display_fingerprint();
        let prev_capability = self.state.active_capability.clone();

        // Only record measured FPS / Governor metrics once the scene is actually visually ready
        // (never report a fake 60 FPS while a loading bar like `SHAPING EIGHT WORLDS` is running).
        if self.state.scene_ready || ev.kind == SceneBridgeEventKind::FirstFrameReady {
            if let Some(fps) = ev.fps.filter(|&v| v > 0) {
                self.state.live_fps = Some(fps);
            }
            if let Some(ms) = ev.frame_ms.filter(|v| v.is_finite() && *v > 0.0) {
                self.state.live_frame_ms = Some(ms);
            }
            if let Some(drs) = ev.drs_scale.filter(|v| v.is_finite() && *v > 0.0) {
                self.state.live_drs_scale = Some(drs);
            }
            if let Some(active) = ev.governor_active {
                self.state.governor_active = active;
            }
        }
        if let Some(scale) = ev.dpr_scale.filter(|v| v.is_finite() && *v > 0.0) {
            self.state.live_dpr_scale = Some(scale);
        }
        if let Some(ref cap) = ev.capability
            && !cap.trim().is_empty()
        {
            self.state.active_capability = Some(cap.clone());
            if cap == "passive_cinema" {
                self.state.interaction_mode = SceneInteractionMode::Browse;
                self.state.tour_supported = false;
            }
        }

        match ev.kind {
            SceneBridgeEventKind::SwipeNext => {
                if !self.is_stage_occluded() {
                    self.state.arm_external_wheel_swipe_cooldown(1);
                    self.go_next_item(cx);
                }
            }
            SceneBridgeEventKind::SwipePrev => {
                if !self.is_stage_occluded() {
                    self.state.arm_external_wheel_swipe_cooldown(-1);
                    self.go_prev_item(cx);
                }
            }
            // DOM `ready` fires before loaders/WebGL finish; wait strictly for `FirstFrameReady`.
            SceneBridgeEventKind::Ready => {}
            SceneBridgeEventKind::FirstFrameReady => {
                // Step 1: Ensure every non-active slot is strictly parked & audio-suspended.
                self.suspend_non_active_slots();

                let auto_tour = active_item
                    .as_ref()
                    .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
                let resume_js = build_scene_resume_and_focus_js_with_tour(
                    self.state.is_muted,
                    self.state.perf_tier.as_dpr_param(),
                    auto_tour,
                );
                if let Some(ref item) = active_item {
                    #[cfg(target_os = "macos")]
                    if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                        slot.meta.warm_ready = true;
                        slot.is_prewarming = false;
                        slot.meta.preloaded_paused = false;
                    }
                    #[cfg(not(target_os = "macos"))]
                    if let Some(slot) = self.cef_pool.get_mut(&item.id) {
                        slot.meta.warm_ready = true;
                        slot.is_prewarming = false;
                        slot.meta.preloaded_paused = false;
                    }
                }
                self.state.scene_ready = true;
                self.state.stage_loading = false;
                self.active_ready_at = Some(Instant::now());
                self.pending_focus_claim = true;

                #[cfg(target_os = "macos")]
                {
                    let occluded = self.is_stage_occluded();
                    let spring_active = self.swipe_spring.is_active();
                    let is_muted = self.state.is_muted;
                    let popover = self.popover_passthrough;
                    let allow_input =
                        !occluded && !popover && self.state.active_input == SceneInputField::None;
                    let stage_bounds = self.latest_stage_bounds;
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                            if !occluded && !spring_active {
                                if let Some(bounds) = stage_bounds {
                                    // Strict activation order:
                                    // 2. Sync exact bounds + reveal Active
                                    // 3. Apply explicit media suspension
                                    // 4. Claim firstResponder
                                    // 5. Evaluate resumeView({ muted, autoTour }) AFTER steps 2–4
                                    slot.handle.set_popover_passthrough(popover);
                                    slot.handle
                                        .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                                    slot.handle.force_set_media_suspended(is_muted);
                                    slot.handle.set_allow_first_responder(allow_input);
                                    if allow_input {
                                        slot.handle.claim_first_responder();
                                        self.pending_focus_claim = false;
                                    }
                                    slot.handle.evaluate_js(&resume_js);
                                } else {
                                    // Wait for deferred post-paint `sync_native_wkwebview` to size
                                    // and reveal at exact bounds before running `resumeView`.
                                    slot.meta.preloaded_paused = true;
                                }
                            } else if !occluded {
                                // Swipe spring still gliding (<=180ms): hold reveal cleanly until settle.
                                slot.meta.preloaded_paused = true;
                            } else {
                                slot.meta.preloaded_paused = true;
                                slot.handle.set_allow_first_responder(false);
                                slot.handle.force_set_media_suspended(true);
                                slot.handle
                                    .set_scene_presentation(SceneSlotPresentation::Parked);
                            }
                        }
                    }
                    self.native_sync_dirty = true;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.eval_scene_js(&resume_js);
                }

                // Begin FPS-gated adaptive stabilization timer (1200ms base, >=42 FPS gate, 2500ms fallback).
                self.schedule_staggered_prewarm(cx);
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                if !self.state.is_active_passive_cinema() {
                    self.state.interaction_mode = SceneInteractionMode::parse_str(&ev.detail);
                }
                #[cfg(target_os = "macos")]
                if !self.is_stage_occluded()
                    && !self.swipe_spring.is_active()
                    && self.state.active_input == SceneInputField::None
                {
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get(&item.id) {
                            if slot.meta.warm_ready
                                && !slot.is_prewarming
                                && !slot.handle.is_hidden()
                            {
                                slot.handle.claim_first_responder();
                            }
                        }
                    }
                }
                cx.notify();
            }
            SceneBridgeEventKind::TourStateChanged => {
                self.state.apply_tour_state_event(
                    ev.tour_supported,
                    ev.tour_state.as_deref(),
                    ev.tour_elapsed_secs,
                    ev.tour_duration_secs,
                );
                let after_fp = self.state.telemetry_display_fingerprint();
                if before_fp != after_fp || prev_capability != self.state.active_capability {
                    cx.notify();
                }
            }
            SceneBridgeEventKind::InteractionAutoTakeover => {
                if self.state.is_active_passive_cinema() {
                    return;
                }
                self.state.apply_auto_takeover();
                // Auto-fade bottom keycap chips once the user actively starts playing!
                self.state.keycaps_visible = false;
                self.pending_focus_claim = true;
                #[cfg(target_os = "macos")]
                if !self.is_stage_occluded() && self.state.active_input == SceneInputField::None {
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get(&item.id) {
                            if slot.meta.warm_ready
                                && !slot.is_prewarming
                                && !slot.handle.is_hidden()
                            {
                                slot.handle.claim_first_responder();
                                slot.handle.evaluate_js(SCENE_FOCUS_JS);
                                self.pending_focus_claim = false;
                            }
                        }
                    }
                }
                cx.notify();
            }
            SceneBridgeEventKind::Error => {
                let msg = if ev.detail.trim().is_empty() {
                    "Scene runtime error".to_string()
                } else {
                    ev.detail
                };
                self.state.stage_loading = false;
                self.state.stage_error = Some(msg);
                self.hide_all_wk_pool_slots();
                cx.notify();
            }
        }
    }

    /// Registers a fetched or freshly published scene bundle into the loopback runtime (or buffers
    /// it in `pending_dynamic_scenes` if the runtime server is still starting).
    pub fn register_dynamic_bundle(
        &mut self,
        scene_id: &str,
        entry: DynamicSceneRegistration,
        cx: &mut Context<Self>,
    ) {
        let slug = entry.slug.clone();
        self.state.fetching_bundle_ids.remove(scene_id);
        self.state.stage_error = None;
        if let Some(ref srv) = self.runtime_server {
            srv.register_dynamic_scene(entry);
            self.state.hydrated_bundle_ids.insert(scene_id.to_string());
        } else {
            self.state.queue_pending_dynamic_bundle(scene_id, entry);
        }
        if self
            .state
            .active_scene()
            .is_some_and(|s| s.id == scene_id || s.slug == slug)
        {
            self.loaded_stage_url.clear();
            self.mark_native_sync_dirty();
            self.sync_active_stage(cx);
        }
        cx.notify();
    }

    /// Records a bundle download failure cleanly so the stage shows an honest error + Retry button.
    pub fn on_bundle_fetch_failed(
        &mut self,
        scene_id: &str,
        err: String,
        cx: &mut Context<Self>,
    ) {
        self.state.fetching_bundle_ids.remove(scene_id);
        if self
            .state
            .active_scene()
            .is_some_and(|s| s.id == scene_id)
        {
            self.state.stage_loading = false;
            self.state.stage_error = Some(err);
            self.hide_all_wk_pool_slots();
            cx.notify();
        }
    }

    /// O(1) lock-free lookup against the cached installed `.fapp` ID set (refreshed on host/catalog
    /// and install events so `render()` never locks `installer.registry` or clones manifests).
    fn is_fapp_installed_locally(&self, app_id: &str) -> bool {
        self.installed_fapp_ids_cache
            .contains(&app_id.trim().to_ascii_lowercase())
    }

    fn is_fapp_ram_mounted(&self, app_id: &str) -> bool {
        self.runtime_server
            .as_ref()
            .is_some_and(|srv| srv.has_ram_mounted_app(app_id))
    }

    fn is_fapp_ready_for_loopback(&self, app_id: &str) -> bool {
        self.is_fapp_ram_mounted(app_id) || self.is_fapp_installed_locally(app_id)
    }

    /// Resolves the live WebView target URL for any swipe item (with `?muted`, `?preload`, `?dpr`).
    fn resolve_stage_target_for_item(
        &self,
        item: &ImmersiveFeedItem,
        preload: bool,
    ) -> Option<ActiveStageTarget> {
        use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;

        let effective_muted = if preload { true } else { self.state.is_muted };
        let perf_tier = self.state.perf_tier;
        match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                distribution_kind,
                launch_url,
                installed,
                ..
            } => {
                if *distribution_kind == AppDistributionKind::HostedUrl {
                    if preload {
                        // Never silently pre-fetch external third-party URLs in the background.
                        return None;
                    }
                    let raw = launch_url.as_deref()?.trim();
                    if !browser_policy::is_public_http_url(raw) {
                        return None;
                    }
                    let origin = browser_policy::destination_origin(raw)?;
                    return Some(ActiveStageTarget::HostedWeb {
                        app_id: app_id.clone(),
                        url: raw.to_string(),
                        origin,
                    });
                }
                let srv = self.runtime_server.as_ref()?;
                if !(*installed || self.is_fapp_ready_for_loopback(app_id)) {
                    return None;
                }
                let mode = if preload {
                    item.initial_interaction_mode()
                } else {
                    self.state.interaction_mode
                };
                let base = srv.fapp_entry_url(app_id, mode, item.should_autoplay_tour());
                Some(ActiveStageTarget::Loopback(append_loopback_runtime_params(
                    &base,
                    effective_muted,
                    preload,
                    perf_tier,
                )))
            }
            ImmersiveItemPayload::CodeScene(scene) => {
                let srv = self.runtime_server.as_ref()?;
                if !srv.has_dynamic_scene(&scene.slug) {
                    return None;
                }
                let video_mode = !preload
                    && self.state.playback_mode == CodeScenePlaybackMode::Video
                    && scene.video_url.is_some();
                let mode = if preload {
                    item.initial_interaction_mode()
                } else {
                    self.state.interaction_mode
                };
                let base = srv.scene_url(&scene.slug, video_mode, true, mode);
                Some(ActiveStageTarget::Loopback(append_loopback_runtime_params(
                    &base,
                    effective_muted,
                    preload,
                    perf_tier,
                )))
            }
            ImmersiveItemPayload::Game {
                id,
                app_id,
                launch_url,
                ..
            } => {
                if let Some(aid) = app_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if self.is_fapp_ready_for_loopback(aid) {
                        let srv = self.runtime_server.as_ref()?;
                        let base = srv.fapp_entry_url(aid, SceneInteractionMode::Explore, false);
                        return Some(ActiveStageTarget::Loopback(append_loopback_runtime_params(
                            &base,
                            effective_muted,
                            preload,
                            perf_tier,
                        )));
                    }
                }
                if preload {
                    return None;
                }
                if let Some(raw) = launch_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if browser_policy::is_public_http_url(raw) {
                        if let Some(origin) = browser_policy::destination_origin(raw) {
                            return Some(ActiveStageTarget::HostedWeb {
                                app_id: app_id.clone().unwrap_or_else(|| id.clone()),
                                url: raw.to_string(),
                                origin,
                            });
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn active_stage_target(&self) -> Option<ActiveStageTarget> {
        let item = self.state.active_item()?;
        self.resolve_stage_target_for_item(&item, false)
    }

    /// Returns the live WebView URL when the active item is ready to mount immediately.
    pub fn active_stage_url(&self) -> Option<String> {
        match self.active_stage_target()? {
            ActiveStageTarget::Loopback(u) => Some(u),
            ActiveStageTarget::HostedWeb { url, .. } => Some(url),
        }
    }

    fn insert_cover_cache_entry(&self, item_id: &str, decoded: Option<Arc<RenderImage>>) {
        let mut cache = self.cover_image_cache.borrow_mut();
        if cache.len() >= 32 {
            for (_, old) in cache.drain() {
                if let Some(img_arc) = old {
                    crate::ui::enqueue_evicted_render_image(img_arc);
                }
            }
        }
        cache.insert(item_id.to_string(), decoded);
    }

    /// Pure in-memory cover lookup for `render_live_stage` — ZERO synchronous disk I/O, SHA-256,
    /// or PNG/JPEG decoding on the GPUI UI thread (all local and remote covers decode on the
    /// background executor via [`Self::schedule_cover_prefetches`]).
    fn resolve_item_cover_image(&self, item: &ImmersiveFeedItem) -> Option<ImageSource> {
        if let Some(cached) = self.cover_image_cache.borrow().get(&item.id) {
            return cached.clone().map(ImageSource::Render);
        }
        let cover_rel = item.cover_asset()?;
        let lower = cover_rel.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("data:image/")
            || lower.starts_with("file://")
        {
            return resolve_stage_image_source(cover_rel);
        }
        None
    }

    /// Asynchronously loads & decodes cover thumbnails for `N`, `N+1`, and `N+2` off the UI thread
    /// (verified local `~/.fabushi/apps/` assets on `background_executor()`, or cloud `/cover` via
    /// `FetchPluginCover`), guaranteeing zero UI-thread disk/decode stalls.
    fn schedule_cover_prefetches(&mut self, cx: &mut Context<Self>) {
        for (item_id, app_id, cover_rel) in self.state.cover_prefetch_targets_with_paths(2) {
            if self.cover_image_cache.borrow().contains_key(&item_id)
                || self.fetching_cover_ids.contains(&item_id)
            {
                continue;
            }
            self.fetching_cover_ids.insert(item_id.clone());
            if self.is_fapp_installed_locally(&app_id)
                && let Some(ref host) = self.fapp_host
            {
                let installer = host.installer_arc();
                let item_id_bg = item_id.clone();
                let app_id_bg = app_id.clone();
                let clean_rel = cover_rel.trim().trim_start_matches('/').to_string();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let decoded = app
                        .background_executor()
                        .spawn(async move {
                            let asset = installer
                                .resolve_verified_asset_arc(&app_id_bg, &clean_rel)
                                .or_else(|_| {
                                    if !clean_rel.starts_with("ui/web/") {
                                        installer.resolve_verified_asset_arc(
                                            &app_id_bg,
                                            &format!("ui/web/{clean_rel}"),
                                        )
                                    } else {
                                        Err(fabushi_harness::apps::InstallerError::AssetNotFound {
                                            app_id: app_id_bg.clone(),
                                            rel_path: clean_rel.clone(),
                                        })
                                    }
                                })
                                .ok()?;
                            decode_image_bytes_to_render_image(&asset.bytes)
                        })
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        this.on_plugin_cover_loaded(&item_id_bg, decoded, true, cx);
                    });
                })
                .detach();
            } else {
                cx.emit(ScenesWorkspaceEvent::FetchPluginCover { item_id, app_id });
            }
        }
    }

    /// Maintains up to `MAX_CONCURRENT_CLOUD_PREFETCHES` (3) concurrent background cloud `.fapp`
    /// zero-disk RAM streams in strict lookahead priority order (`N+1` highest, `N+2`, `N+3`, `N-1`).
    fn schedule_background_cloud_prefetches(&mut self, cx: &mut Context<Self>) {
        let Some(ref srv) = self.runtime_server else {
            return;
        };
        // Keep `ram_mounted_plugin_ids` synchronized with the bounded 64 MiB RAM LRU store so
        // previously evicted slides re-stream cleanly when approached again.
        self.state
            .ram_mounted_plugin_ids
            .retain(|id| srv.has_ram_mounted_app(id));

        let active_app_id = self
            .state
            .active_item()
            .and_then(|it| it.ui_plugin_app_id().map(ToString::to_string));
        let bg_in_flight = self
            .state
            .downloading_plugin_ids
            .iter()
            .filter(|id| {
                active_app_id
                    .as_deref()
                    .is_none_or(|a| !a.eq_ignore_ascii_case(id))
            })
            .count();
        let budget = MAX_CONCURRENT_CLOUD_PREFETCHES.saturating_sub(bg_in_flight);
        if budget == 0 {
            return;
        }
        for (next_app_id, next_ver, next_dl, _) in self.state.next_prefetch_plugins(budget) {
            if self
                .state
                .downloading_plugin_ids
                .insert(next_app_id.clone())
            {
                cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                    app_id: next_app_id,
                    version: next_ver,
                    download_url: next_dl,
                    local_fapp_path: None,
                    prefetch_only: true,
                });
            }
        }
    }

    fn request_active_item_hydration(&mut self, cx: &mut Context<Self>) {
        use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;

        let Some(item) = self.state.active_item() else {
            return;
        };
        match item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                version,
                distribution_kind,
                launch_url,
                download_url,
                installed,
                ..
            } => {
                if distribution_kind == AppDistributionKind::HostedUrl {
                    if let Some(raw) = launch_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        if !browser_policy::is_public_http_url(raw) {
                            self.state.stage_loading = false;
                            self.state.stage_error = Some(
                                "在线 Web 游戏地址未通过安全策略校验（仅允许公网 HTTPS）".to_string(),
                            );
                        }
                    } else {
                        self.state.stage_loading = false;
                        self.state.stage_error =
                            Some("该在线 Web 游戏缺少可加载的 HTTPS 地址".to_string());
                    }
                } else if !installed
                    && !self.is_fapp_ready_for_loopback(&app_id)
                    && self.runtime_server.is_some()
                {
                    if self.state.downloading_plugin_ids.insert(app_id.clone()) {
                        self.state.stage_loading = true;
                        self.state.stage_error = None;
                        self.state.plugin_download_status.insert(
                            app_id.clone(),
                            tr_str(
                                &self.language_id,
                                "正在零解包云端直连流式加载...",
                                "Streaming live interactive plugin directly from cloud...",
                            )
                            .to_string(),
                        );
                        cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                            app_id,
                            version,
                            download_url,
                            local_fapp_path: None,
                            prefetch_only: false,
                        });
                    }
                }
            }
            ImmersiveItemPayload::CodeScene(scene) => {
                if self.state.recorded_view_ids.insert(scene.id.clone()) {
                    cx.emit(ScenesWorkspaceEvent::RecordView {
                        scene_id: scene.id.clone(),
                    });
                }
                let already_registered = self
                    .runtime_server
                    .as_ref()
                    .is_some_and(|srv| srv.has_dynamic_scene(&scene.slug))
                    || self
                        .state
                        .pending_dynamic_scenes
                        .contains_key(&scene.slug.trim().to_ascii_lowercase());
                if !already_registered && self.state.fetching_bundle_ids.insert(scene.id.clone()) {
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                    cx.emit(ScenesWorkspaceEvent::FetchSceneBundle {
                        scene_id: scene.id,
                        slug: scene.slug,
                        title: scene.title,
                        video_url: scene.video_url,
                        cover_image_url: scene.cover_image_url,
                    });
                }
            }
            ImmersiveItemPayload::Game {
                app_id: Some(aid),
                launch_url: None,
                ..
            } => {
                if !self.is_fapp_ready_for_loopback(&aid)
                    && self.runtime_server.is_some()
                    && self.state.downloading_plugin_ids.insert(aid.clone())
                {
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                    cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                        app_id: aid,
                        version: "1.0.0".to_string(),
                        download_url: None,
                        local_fapp_path: None,
                        prefetch_only: false,
                    });
                }
            }
            _ => {}
        }

        // Prefetch lightweight covers (`N`, `N+1`, `N+2`) and up to 3 concurrent cloud zero-disk
        // RAM streams (`N+1` highest priority, `N+2`, `N+3`) immediately (zero GPU/WebView cost).
        self.schedule_cover_prefetches(cx);
        self.schedule_background_cloud_prefetches(cx);
    }

    /// Pins the `[active, prev, next]` `.fapp` app IDs on `LocalSceneRuntimeServer`'s 64 MiB RAM
    /// store so background prefetches for `N+2`/`N+3` never LRU-evict the currently viewed or
    /// prewarming scene.
    fn sync_ram_pinned_window(&self) {
        let Some(ref srv) = self.runtime_server else {
            return;
        };
        let active = self.state.active_item();
        let (prev, next) = self.state.neighbor_items();
        let mut pinned_owned: Vec<String> = Vec::with_capacity(3);
        for item in [active.as_ref(), prev.as_ref(), next.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(aid) = item.ui_plugin_app_id()
                && !pinned_owned
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(aid))
            {
                pinned_owned.push(aid.to_string());
            }
        }
        let refs: Vec<&str> = pinned_owned.iter().map(String::as_str).collect();
        srv.set_ram_pinned_apps(&refs);
    }

    /// Unified slide transition handler with optional 180ms 120Hz damped-spring vertical glide.
    fn transition_to_current_slide_with_spring(
        &mut self,
        outgoing: Option<OutgoingSlideSnapshot>,
        dir: i8,
        cx: &mut Context<Self>,
    ) {
        self.begin_swipe_spring_transition(dir, outgoing, cx);
        self.transition_to_current_slide(cx);
    }

    /// Processes a wheel-to-swipe gesture over the live stage (`Browse` mode / passive cinema)
    /// capturing the outgoing frame/cover before stepping so the 120Hz spring glides seamlessly.
    pub(super) fn handle_stage_wheel_swipe(&mut self, delta_y: f32, cx: &mut Context<Self>) -> bool {
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        if self.state.handle_wheel_step(delta_y) {
            let dir = self.state.last_transition_dir;
            self.transition_to_current_slide_with_spring(outgoing, dir, cx);
            return true;
        }
        false
    }

    /// Unified slide transition handler: cancels any pending neighbor prewarm, parks outgoing
    /// slots, promotes an already-warm pooled slot in `<16ms` with strict bounds-first activation
    /// ordering (or shows instant cover + shimmer while booting cold), and starts hydration.
    pub(super) fn transition_to_current_slide(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_prewarm();
        self.sync_ram_pinned_window();
        self.suspend_non_active_slots();
        self.pending_focus_claim = true;
        if self.state.native_engine_enabled {
            self.hide_all_wk_pool_slots();
            self.load_active_item_into_native_world(cx);
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.wkwebview_freeze_image = None;
            self.native_sync_dirty = true;
        }
        if let Some(active) = self.state.active_item() {
            let resume_js = build_scene_resume_and_focus_js_with_tour(
                self.state.is_muted,
                self.state.perf_tier.as_dpr_param(),
                active.should_autoplay_tour(),
            );
            #[cfg(target_os = "macos")]
            {
                let occluded = self.is_stage_occluded();
                let spring_active = self.swipe_spring.is_active();
                let is_muted = self.state.is_muted;
                let popover = self.popover_passthrough;
                let allow_input =
                    !occluded && !popover && self.state.active_input == SceneInputField::None;
                let stage_bounds = self.latest_stage_bounds;
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    let is_warm = slot.meta.warm_ready;
                    self.loaded_stage_url = slot.meta.url.clone();
                    if is_warm {
                        slot.is_prewarming = false;
                        self.state.scene_ready = true;
                        self.state.stage_loading = false;
                        self.state.stage_error = None;
                        self.active_ready_at = Some(Instant::now());
                        if !occluded && !spring_active {
                            if let Some(bounds) = stage_bounds {
                                // Strict activation order:
                                // 2. Sync bounds + reveal Active (never unhide at 1280x800!)
                                // 3. Explicit media suspension
                                // 4. Claim firstResponder
                                // 5. Evaluate resumeView({ muted, autoTour }) AFTER steps 2–4
                                slot.meta.preloaded_paused = false;
                                slot.handle.set_popover_passthrough(popover);
                                slot.handle
                                    .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                                slot.handle.force_set_media_suspended(is_muted);
                                slot.handle.set_allow_first_responder(allow_input);
                                if allow_input {
                                    slot.handle.claim_first_responder();
                                    self.pending_focus_claim = false;
                                }
                                slot.handle.evaluate_js(&resume_js);
                            } else {
                                // Defer reveal + resumeView until post-paint knows stage bounds.
                                slot.meta.preloaded_paused = true;
                            }
                        } else if !occluded {
                            // 180ms GPUI 120Hz spring transition gliding: keep warm view parked
                            // until settle so AppKit NSView never hard-cuts over the spring glide.
                            slot.meta.preloaded_paused = true;
                            slot.handle.set_allow_first_responder(false);
                            slot.handle.force_set_media_suspended(true);
                            slot.handle
                                .set_scene_presentation(SceneSlotPresentation::Parked);
                        } else {
                            slot.meta.preloaded_paused = true;
                            slot.handle.set_allow_first_responder(false);
                            slot.handle.force_set_media_suspended(true);
                            slot.handle
                                .set_scene_presentation(SceneSlotPresentation::Parked);
                        }
                        self.wk_pool.touch(&active.id);
                        self.request_active_item_hydration(cx);
                        self.schedule_staggered_prewarm(cx);
                        cx.notify();
                        return;
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(slot) = self.cef_pool.get_mut(&active.id) {
                let is_warm = slot.meta.warm_ready;
                let active_tid = slot.handle;
                self.loaded_stage_url = slot.meta.url.clone();
                if is_warm {
                    slot.meta.preloaded_paused = false;
                    slot.is_prewarming = false;
                    self.state.scene_ready = true;
                    self.state.stage_loading = false;
                    self.state.stage_error = None;
                    self.active_ready_at = Some(Instant::now());
                    self.cef_pool.touch(&active.id);
                    self.activate_cef_pool_tab(active_tid, true, Some(&resume_js), cx);
                    self.request_active_item_hydration(cx);
                    self.schedule_staggered_prewarm(cx);
                    cx.notify();
                    return;
                }
            }
        }
        self.loaded_stage_url.clear();
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn sync_active_stage(&mut self, cx: &mut Context<Self>) {
        self.sync_ram_pinned_window();
        if self.state.native_engine_enabled {
            self.hide_all_wk_pool_slots();
            self.load_active_item_into_native_world(cx);
            return;
        }
        let Some(item) = self.state.active_item() else {
            self.hide_all_wk_pool_slots();
            return;
        };
        if !item.uses_live_webview() {
            self.state.stage_loading = false;
            self.hide_all_wk_pool_slots();
            return;
        }

        self.request_active_item_hydration(cx);
        let Some(target) = self.active_stage_target() else {
            // Package is streaming/unpacking or runtime server is starting — keep all native
            // WebViews parked so GPUI renders the Instant Cover + Shimmer Loading Card cleanly.
            self.hide_all_wk_pool_slots();
            #[cfg(not(target_os = "macos"))]
            if let Some(ref surf) = self.cef_surface {
                surf.update(cx, |s, _| s.clear_rendered_frame());
            }
            return;
        };

        let target_url = match &target {
            ActiveStageTarget::Loopback(u) => u.clone(),
            ActiveStageTarget::HostedWeb { url, .. } => url.clone(),
        };

        #[cfg(target_os = "macos")]
        {
            let target_route = canonical_stage_route_key(&target_url);
            if self.wk_pool.contains_item(&item.id)
                && canonical_stage_route_key(&self.loaded_stage_url) == target_route
                && self.state.stage_error.is_none()
            {
                return;
            }
            self.loaded_stage_url = target_url.clone();
            let already_warm = self.wk_pool.is_warm_ready(&item.id);
            self.state.scene_ready = already_warm;
            self.state.stage_loading = !already_warm;
            self.state.stage_error = None;
            self.wkwebview_freeze_image = None;
            self.native_sync_dirty = true;
            if already_warm {
                self.active_ready_at.get_or_insert_with(Instant::now);
                self.schedule_staggered_prewarm(cx);
            }
            // All AppKit `WKWebView` sizing, recycling, loading, and presentation updates run
            // cleanly in the deferred post-paint `sync_native_wkwebview` pass.
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.sync_cef_pool_for_active(
                &item,
                &target_url,
                matches!(target, ActiveStageTarget::HostedWeb { .. }),
                cx,
            );
        }
    }

    /// Reloads the active live stage cleanly (reserving `force_load_url` strictly for explicit
    /// user reloads so cache is bypassed only on demand).
    pub fn reload_active_stage(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_prewarm();
        self.swipe_spring.cancel();
        self.outgoing_slide_snapshot = None;
        self.state.bump_slide_gen();
        self.state.stage_error = None;
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.state.live_fps = None;
        self.state.live_frame_ms = None;
        self.state.live_drs_scale = None;
        self.loaded_stage_url.clear();
        self.pending_focus_claim = true;

        if self.state.native_engine_enabled {
            self.native_world_stage.clear();
            self.load_active_item_into_native_world(cx);
            cx.notify();
            return;
        }

        if let Some(item) = self.state.active_item() {
            #[cfg(target_os = "macos")]
            {
                self.force_reload_pending_item_id = Some(item.id.clone());
                if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = true;
                    slot.meta.preloaded_paused = false;
                    slot.meta.url.clear();
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
                self.native_sync_dirty = true;
            }
            #[cfg(not(target_os = "macos"))]
            {
                if let Some(slot) = self.cef_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = false;
                    slot.meta.url.clear();
                }
                if let Some(ref surf) = self.cef_surface {
                    surf.update(cx, |s, _| s.clear_rendered_frame());
                }
            }
        }

        if let Some(scene) = self.state.active_scene() {
            let has_bundle = self
                .runtime_server
                .as_ref()
                .is_some_and(|srv| srv.has_dynamic_scene(&scene.slug));
            if !has_bundle {
                self.state.hydrated_bundle_ids.remove(&scene.id);
                self.state.fetching_bundle_ids.remove(&scene.id);
            }
        } else if let Some(aid) = self
            .state
            .active_item()
            .and_then(|it| it.ui_plugin_app_id().map(ToString::to_string))
        {
            self.state.downloading_plugin_ids.remove(&aid);
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn reload_active_stage_and_refocus(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.reload_active_stage(cx);
        self.focus_active_stage_surface(window, cx);
    }

    pub fn reload_active_code_scene(&mut self, cx: &mut Context<Self>) {
        self.reload_active_stage(cx);
    }

    // -------------------------------------------------------------------------
    // Linux / Windows CEF 3-Tab Live Pool
    // -------------------------------------------------------------------------

    #[cfg(not(target_os = "macos"))]
    fn eval_js_on_cef_tab(host: Arc<CefEngineHost>, tid: u64, js: &str) {
        let expr = js.to_string();
        let handle = resolve_browser_tokio_handle(None);
        handle.spawn(async move {
            let _ = host
                .send_cdp_async(
                    tid,
                    "Runtime.evaluate",
                    serde_json::json!({
                        "expression": expr,
                        "returnByValue": false,
                        "awaitPromise": false,
                    }),
                )
                .await;
        });
    }

    #[cfg(not(target_os = "macos"))]
    fn activate_cef_pool_tab(
        &mut self,
        active_tid: u64,
        is_warm: bool,
        resume_js: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.cef_host.clone() else {
            return;
        };
        let hidden_tids: Vec<u64> = self
            .cef_pool
            .iter()
            .filter_map(|s| (s.handle != active_tid).then_some(s.handle))
            .collect();
        host.activate_pooled_tabs(active_tid, &hidden_tids);
        if let Some(js) = resume_js {
            Self::eval_js_on_cef_tab(Arc::clone(&host), active_tid, js);
        }
        if let Some(ref surf) = self.cef_surface {
            let pal = self.palette;
            let lang = self.language_id.clone();
            surf.update(cx, |s, scx| {
                s.set_direct_game_input(true);
                if !is_warm {
                    s.clear_rendered_frame();
                }
                s.set_tab_id(active_tid, scx);
                s.set_palette(pal, lang, scx);
            });
        } else {
            let host_clone = Arc::clone(&host);
            let handle = resolve_browser_tokio_handle(None);
            let pal = self.palette;
            let lang = self.language_id.clone();
            let surf = cx.new(move |scx| {
                let mut surface =
                    CefEngineSurface::new(host_clone, active_tid, Some(handle), pal, lang, scx);
                surface.set_direct_game_input(true);
                surface
            });
            self.cef_surface = Some(surf);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn sync_cef_pool_for_active(
        &mut self,
        item: &ImmersiveFeedItem,
        url: &str,
        is_hosted: bool,
        cx: &mut Context<Self>,
    ) {
        if is_headless_test_env() {
            return;
        }
        let Some(host) = self.cef_host.clone() else {
            self.state.stage_loading = false;
            self.state.stage_error =
                Some("Browser engine unavailable on this platform".to_string());
            return;
        };

        let (prev_item, next_item) = self.state.neighbor_items();
        let mut keep_ids: Vec<String> = vec![item.id.clone()];
        if let Some(ref p) = prev_item {
            keep_ids.push(p.id.clone());
        }
        if let Some(ref n) = next_item {
            keep_ids.push(n.id.clone());
        }
        let keep_refs: Vec<&str> = keep_ids.iter().map(String::as_str).collect();

        for evicted in self.cef_pool.evict_outside(&keep_refs) {
            Self::eval_js_on_cef_tab(Arc::clone(&host), evicted.handle, SCENE_RELEASE_WEBGL_JS);
            host.close_tab(evicted.handle);
        }

        let target_route = canonical_stage_route_key(url);
        let (active_tid, is_warm, resume_js) = if let Some(slot) = self.cef_pool.get_mut(&item.id) {
            let tid = slot.handle;
            let needs_nav = canonical_stage_route_key(&slot.meta.url) != target_route;
            if needs_nav {
                slot.meta.url = url.to_string();
                slot.meta.warm_ready = is_hosted;
                slot.meta.preloaded_paused = false;
                slot.is_prewarming = !is_hosted;
                let _ = host.navigate(tid, url, false);
                (tid, is_hosted, None)
            } else {
                let warm = slot.meta.warm_ready || is_hosted;
                slot.is_prewarming = !warm;
                let resume = if warm && slot.meta.preloaded_paused {
                    slot.meta.preloaded_paused = false;
                    Some(build_scene_resume_and_focus_js_with_tour(
                        self.state.is_muted,
                        self.state.perf_tier.as_dpr_param(),
                        item.should_autoplay_tour(),
                    ))
                } else {
                    None
                };
                (tid, warm, resume)
            }
        } else {
            let new_tid = host.open_tab_with_options(
                url,
                OpenTabOptions::default().with_background(false),
            );
            let meta = PooledSlotMeta {
                item_id: item.id.clone(),
                slug: item.stage_slug(),
                url: url.to_string(),
                is_hosted,
                warm_ready: is_hosted,
                preloaded_paused: false,
                last_used_seq: 0,
            };
            for evicted in self.cef_pool.upsert_and_evict_outside(meta, new_tid, &keep_refs) {
                Self::eval_js_on_cef_tab(
                    Arc::clone(&host),
                    evicted.handle,
                    SCENE_RELEASE_WEBGL_JS,
                );
                host.close_tab(evicted.handle);
            }
            (new_tid, is_hosted, None)
        };

        self.cef_pool.touch(&item.id);
        self.loaded_stage_url = url.to_string();
        self.state.scene_ready = is_warm;
        self.state.stage_loading = !is_warm;
        self.state.stage_error = None;

        self.activate_cef_pool_tab(active_tid, is_warm, resume_js.as_deref(), cx);

        match host.status() {
            EngineStatus::NotInstalled | EngineStatus::Unsupported | EngineStatus::Failed(_) => {
                self.state.stage_loading = false;
            }
            _ => {}
        }

        if is_warm {
            self.active_ready_at.get_or_insert_with(Instant::now);
            self.schedule_staggered_prewarm(cx);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn prewarm_neighbor_cef_if_applicable(&mut self, _cx: &mut Context<Self>) {
        if is_headless_test_env() || !self.can_start_neighbor_prewarm() {
            return;
        }
        let Some(host) = self.cef_host.clone() else {
            return;
        };
        let Some(active) = self.state.active_item() else {
            return;
        };
        let (prev_item, next_item) = self.state.neighbor_items();
        let Some(next) = next_item else {
            return;
        };
        if self.cef_pool.contains_item(&next.id) {
            return;
        }
        let Some(ActiveStageTarget::Loopback(preload_url)) =
            self.resolve_stage_target_for_item(&next, true)
        else {
            return;
        };
        let mut keep_ids: Vec<&str> = vec![active.id.as_str(), next.id.as_str()];
        if let Some(ref p) = prev_item {
            keep_ids.push(p.id.as_str());
        }
        let bg_tid = host.open_tab_with_options(
            &preload_url,
            OpenTabOptions::default().with_background(true),
        );
        let meta = PooledSlotMeta {
            item_id: next.id.clone(),
            slug: next.stage_slug(),
            url: preload_url,
            is_hosted: false,
            warm_ready: false,
            preloaded_paused: true,
            last_used_seq: 0,
        };
        for evicted in self.cef_pool.upsert_and_evict_outside(meta, bg_tid, &keep_ids) {
            Self::eval_js_on_cef_tab(Arc::clone(&host), evicted.handle, SCENE_RELEASE_WEBGL_JS);
            host.close_tab(evicted.handle);
        }
    }

    #[cfg(target_os = "macos")]
    fn prewarm_neighbor_cef_if_applicable(&mut self, _cx: &mut Context<Self>) {}

    // -------------------------------------------------------------------------
    // macOS Native WKWebView 3-Slot Fixed Recycling Pool (Contract A)
    // -------------------------------------------------------------------------

    #[cfg(target_os = "macos")]
    fn park_and_release_recycled_slot(
        slot: &mut StageSlot<EmbeddedWkWebView>,
        bounds: Bounds<Pixels>,
    ) {
        slot.handle.evaluate_js(SCENE_RELEASE_WEBGL_JS);
        slot.handle.set_allow_first_responder(false);
        slot.handle.force_set_media_suspended(true);
        slot.handle
            .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
    }

    #[cfg(target_os = "macos")]
    fn destroy_hosted_slots(slots: Vec<StageSlot<EmbeddedWkWebView>>) {
        for mut evicted in slots {
            evicted.handle.evaluate_js(SCENE_RELEASE_WEBGL_JS);
            evicted.handle.set_allow_first_responder(false);
            evicted.handle.force_set_media_suspended(true);
            evicted
                .handle
                .set_scene_presentation(SceneSlotPresentation::Parked);
            evicted.handle.destroy();
        }
    }

    /// Spawns ONE permanent wakeup listener per fixed `slot_idx` (0, 1, 2) so recycling a pooled
    /// `EmbeddedWkWebView` handle across slides never spawns duplicate tasks or drops events, and
    /// suppresses `cx.notify()` churn from routine background slot KVO updates.
    #[cfg(target_os = "macos")]
    fn spawn_wk_slot_wakeup_listener(
        slot_idx: usize,
        mut wakeup_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while wakeup_rx.recv().await.is_some() {
                let alive = weak
                    .update(app, |this, cx| {
                        let Some((slot_item_id, events, snap_opt)) =
                            this.wk_pool.get_by_slot_idx(slot_idx).map(|slot| {
                                (
                                    slot.meta.item_id.clone(),
                                    slot.handle.drain_webview_events(),
                                    slot.handle.take_pending_bgra_snapshot(),
                                )
                            })
                        else {
                            // If this handle is currently parked in the spare recycler, drain any
                            // trailing events quietly without triggering a UI render.
                            if let Some(spare) = this.wk_pool.get_recycled_mut_by_slot_idx(slot_idx)
                            {
                                let _ = spare.drain_webview_events();
                                let _ = spare.take_pending_bgra_snapshot();
                                return true;
                            }
                            return this.wk_pool.is_slot_idx_alive(slot_idx);
                        };

                        let is_active = this
                            .state
                            .active_item()
                            .is_some_and(|it| it.id == slot_item_id);
                        let mut should_notify = false;
                        for ev in events {
                            if this.handle_wkwebview_slot_event(&slot_item_id, is_active, ev, cx) {
                                should_notify = true;
                            }
                        }
                        if is_active {
                            if let Some(snap) = snap_opt {
                                if let Some(rgba) = image::RgbaImage::from_raw(
                                    snap.width,
                                    snap.height,
                                    snap.bgra,
                                ) {
                                    this.wkwebview_freeze_image = Some(Arc::new(
                                        RenderImage::new(vec![image::Frame::new(rgba)]),
                                    ));
                                    should_notify = true;
                                }
                            }
                        }
                        if should_notify {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Last-resort safety fallback for an active loopback page that finishes HTML navigation yet
    /// fails to emit `first_frame_ready` within `ACTIVE_STAGE_READY_FALLBACK_MS` (e.g., a broken
    /// or non-bridge custom HTML bundle). Never used for background prewarm slots.
    #[cfg(target_os = "macos")]
    fn schedule_active_stage_ready_fallback(
        &mut self,
        item_id: String,
        expected_slide_gen: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(std::time::Duration::from_millis(
                    ACTIVE_STAGE_READY_FALLBACK_MS,
                ))
                .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.active_slide_gen != expected_slide_gen
                    || this.state.scene_ready
                    || this.state.stage_error.is_some()
                {
                    return;
                }
                let still_active = this
                    .state
                    .active_item()
                    .is_some_and(|it| it.id == item_id);
                if !still_active {
                    return;
                }
                if let Some(slot) = this.wk_pool.get_mut(&item_id) {
                    if !slot.meta.warm_ready {
                        slot.meta.warm_ready = true;
                        slot.is_prewarming = false;
                        slot.meta.preloaded_paused = true;
                        this.state.scene_ready = true;
                        this.state.stage_loading = false;
                        this.active_ready_at = Some(Instant::now());
                        this.pending_focus_claim = true;
                        this.native_sync_dirty = true;
                        this.schedule_staggered_prewarm(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Binds `item` to a recycled loopback `EmbeddedWkWebView` handle (ZERO destroy/recreate on
    /// swipe!) or lazily allocates up to 3 isolated `scene_slot_isolated(slot_idx)` handles.
    /// Third-party `HostedWeb` apps always use dedicated origin-isolated containers.
    #[cfg(target_os = "macos")]
    fn bind_or_recycle_wk_pool_slot(
        &mut self,
        window: &Window,
        item: &ImmersiveFeedItem,
        target: &ActiveStageTarget,
        bounds: Bounds<Pixels>,
        preload: bool,
        force_reload: bool,
        keep_refs: &[&str],
        cx: &mut Context<Self>,
    ) -> bool {
        // First recycle any slots outside `[prev, active, next]` so spare handles are immediately
        // available for reuse without ever destroying/re-allocating loopback `WKWebView`s.
        let displaced_hosted = self.wk_pool.recycle_outside(keep_refs, |slot| {
            Self::park_and_release_recycled_slot(slot, bounds);
        });
        Self::destroy_hosted_slots(displaced_hosted);

        let (url, is_hosted) = match target {
            ActiveStageTarget::Loopback(u) => (u.clone(), false),
            ActiveStageTarget::HostedWeb { url, .. } => (url.clone(), true),
        };

        let (slot_idx, mut wv, reused_from_pool) = if !is_hosted {
            if let Some((idx, handle)) = self.wk_pool.take_recycled_handle() {
                (idx, handle, true)
            } else {
                let idx = self.wk_pool.allocate_slot_idx();
                let cfg = WkWebViewConfig::scene_slot_isolated(idx);
                let Some((wv, wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg)
                else {
                    return false;
                };
                wv.set_auto_claim_on_click(true);
                Self::spawn_wk_slot_wakeup_listener(idx, wakeup_rx, cx);
                (idx, wv, false)
            }
        } else {
            let ActiveStageTarget::HostedWeb { app_id, origin, .. } = target else {
                return false;
            };
            let idx = self.wk_pool.allocate_slot_idx();
            let cfg = WkWebViewConfig::hosted_web_isolated(
                app_id.as_str(),
                None,
                vec![origin.clone()],
                false,
            );
            let Some((wv, wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg) else {
                return false;
            };
            wv.set_auto_claim_on_click(true);
            Self::spawn_wk_slot_wakeup_listener(idx, wakeup_rx, cx);
            (idx, wv, false)
        };

        // ALWAYS size to exact stage bounds in `Prewarming` presentation BEFORE loading so the
        // view NEVER flashes at hardcoded `(0, 0, 1280, 800)` and `DisplayRefreshMonitor` drives
        // WebGL shader compilation + loader dismissal invisibly (`alphaValue = 0.001`).
        wv.set_allow_first_responder(false);
        wv.sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
        wv.force_set_media_suspended(true);

        let ok = if force_reload {
            wv.force_load_url(&url)
        } else {
            wv.load_url_cached(&url)
        };
        if !ok {
            wv.set_scene_presentation(SceneSlotPresentation::Parked);
            if reused_from_pool && !is_hosted {
                self.wk_pool.push_recycled_handle(slot_idx, wv);
            } else {
                wv.destroy();
            }
            return false;
        }

        let meta = PooledSlotMeta {
            item_id: item.id.clone(),
            slug: item.stage_slug(),
            url,
            is_hosted,
            warm_ready: false,
            preloaded_paused: preload,
            last_used_seq: 0,
        };
        let to_destroy = self.wk_pool.insert_bound_and_recycle_outside(
            slot_idx,
            true,
            meta,
            wv,
            keep_refs,
            |slot| Self::park_and_release_recycled_slot(slot, bounds),
        );
        Self::destroy_hosted_slots(to_destroy);
        true
    }

    /// Deferred post-paint native `WKWebView` synchronizer (invoked exclusively via
    /// `window.defer`, NEVER synchronously inside GPUI's `canvas` `paint()` pass).
    #[cfg(target_os = "macos")]
    fn sync_native_wkwebview(
        &mut self,
        window: &Window,
        bounds: Bounds<Pixels>,
        show_native: bool,
        cx: &mut Context<Self>,
    ) {
        if is_headless_test_env() {
            return;
        }
        let active_item = self.state.active_item();
        let (prev_item, next_item) = self.state.neighbor_items();

        let mut keep_ids: Vec<String> = Vec::with_capacity(3);
        if let Some(ref a) = active_item {
            keep_ids.push(a.id.clone());
        }
        if let Some(ref p) = prev_item {
            keep_ids.push(p.id.clone());
        }
        if let Some(ref n) = next_item {
            keep_ids.push(n.id.clone());
        }
        let keep_refs: Vec<&str> = keep_ids.iter().map(String::as_str).collect();

        // 1. Recycle loopback slots outside `[prev, active, next]` (ZERO `WKWebView` destruction!).
        let displaced_hosted = self.wk_pool.recycle_outside(&keep_refs, |slot| {
            Self::park_and_release_recycled_slot(slot, bounds);
        });
        Self::destroy_hosted_slots(displaced_hosted);

        // Keep recycled spare handles sized to current stage bounds & strictly parked.
        self.wk_pool.for_each_recycled_mut(|_, handle| {
            handle.set_allow_first_responder(false);
            handle.force_set_media_suspended(true);
            handle.sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
        });

        let popover_passthrough = self.popover_passthrough;
        let active_id_ref = active_item.as_ref().map(|a| a.id.as_str());
        let allow_bg_prewarm = show_native && self.can_start_neighbor_prewarm();

        // 2. Keep all non-active slots strictly sized & silent (`Prewarming` only when `N+1` is
        //    actively prewarming after the 500ms settle window; `Parked` otherwise).
        for slot in self.wk_pool.iter_mut() {
            if active_id_ref != Some(slot.meta.item_id.as_str()) {
                slot.handle.set_allow_first_responder(false);
                slot.handle.force_set_media_suspended(true);
                let pres = if allow_bg_prewarm && slot.is_prewarming && !slot.meta.warm_ready {
                    SceneSlotPresentation::Prewarming
                } else {
                    slot.is_prewarming = false;
                    SceneSlotPresentation::Parked
                };
                slot.handle.sync_scene_bounds(bounds, pres);
            }
        }

        let (Some(active), Some(target)) = (
            active_item,
            if show_native {
                self.active_stage_target()
            } else {
                None
            },
        ) else {
            for slot in self.wk_pool.iter_mut() {
                slot.is_prewarming = false;
                slot.handle.set_allow_first_responder(false);
                slot.handle.force_set_media_suspended(true);
                slot.handle
                    .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
            }
            return;
        };

        let target_url = match &target {
            ActiveStageTarget::Loopback(u) => u.clone(),
            ActiveStageTarget::HostedWeb { url, .. } => url.clone(),
        };
        let target_route = canonical_stage_route_key(&target_url);
        let explicit_reload = self
            .force_reload_pending_item_id
            .as_deref()
            .is_some_and(|id| id == active.id);
        if explicit_reload {
            self.force_reload_pending_item_id = None;
        }

        // 3. Ensure active slide has a bound slot in `wk_pool` (recycling a spare when available).
        if !self.wk_pool.contains_item(&active.id) {
            if !self.bind_or_recycle_wk_pool_slot(
                window,
                &active,
                &target,
                bounds,
                false,
                explicit_reload,
                &keep_refs,
                cx,
            ) {
                self.state.stage_loading = false;
                self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
                cx.notify();
                return;
            }
            self.loaded_stage_url = target_url.clone();
            self.state.scene_ready = false;
            self.state.stage_loading = true;
            self.state.stage_error = None;
        }

        let mut load_failed = false;
        let mut active_is_warm = false;
        let is_muted = self.state.is_muted;
        let allow_input = !popover_passthrough && self.state.active_input == SceneInputField::None;
        let auto_tour = active.should_autoplay_tour();
        let dpr_param = self.state.perf_tier.as_dpr_param();

        if let Some(slot) = self.wk_pool.get_mut(&active.id) {
            let route_changed = canonical_stage_route_key(&slot.meta.url) != target_route;
            if explicit_reload || route_changed {
                slot.meta.warm_ready = false;
                slot.is_prewarming = true;
                slot.meta.preloaded_paused = false;
                slot.handle.set_allow_first_responder(false);
                slot.handle
                    .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                slot.handle.force_set_media_suspended(true);
                let ok = if explicit_reload {
                    slot.handle.force_load_url(&target_url)
                } else {
                    slot.handle.load_url_cached(&target_url)
                };
                if ok {
                    slot.meta.url = target_url.clone();
                    self.loaded_stage_url = target_url;
                    self.state.scene_ready = false;
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                } else {
                    load_failed = true;
                }
            }

            active_is_warm = slot.meta.warm_ready;
            let spring_active = self.swipe_spring.is_active();
            if !load_failed && active_is_warm && !spring_active {
                // Strict activation order:
                // 2. Sync bounds + reveal Active
                // 3. Explicit media suspension
                // 4. Claim firstResponder
                // 5. Evaluate resumeView({ muted, autoTour }) strictly AFTER steps 2–4
                slot.is_prewarming = false;
                slot.handle.set_popover_passthrough(popover_passthrough);
                slot.handle
                    .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                slot.handle.force_set_media_suspended(is_muted);
                slot.handle.set_allow_first_responder(allow_input);
                if allow_input && self.pending_focus_claim {
                    slot.handle.claim_first_responder();
                    self.pending_focus_claim = false;
                }
                if slot.meta.preloaded_paused {
                    slot.meta.preloaded_paused = false;
                    let resume_js =
                        build_scene_resume_and_focus_js_with_tour(is_muted, dpr_param, auto_tour);
                    slot.handle.evaluate_js(&resume_js);
                }
            } else if !load_failed && active_is_warm {
                // Warm slide held parked strictly for the <=180ms GPUI 120Hz spring glide,
                // revealing immediately on settle without AppKit frame-resize churn.
                slot.is_prewarming = false;
                slot.handle.set_popover_passthrough(true);
                slot.handle.set_allow_first_responder(false);
                slot.handle
                    .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
                slot.handle.force_set_media_suspended(true);
            } else if !load_failed {
                // Cold active slide booting toward True Visual Ready: keep in `Prewarming`
                // (`alpha = 0.001, hitTest = nil`) so WebKit renders WebGL behind the GPUI cover.
                slot.is_prewarming = true;
                slot.handle.set_popover_passthrough(true);
                slot.handle.set_allow_first_responder(false);
                slot.handle
                    .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                slot.handle.force_set_media_suspended(true);
            }
        }
        self.wk_pool.touch(&active.id);

        if load_failed {
            self.state.stage_loading = false;
            self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
            cx.notify();
            return;
        }

        // 4. FPS-Gated Adaptive Neighbor Prewarm (Single-Active-GPU Invariant):
        //    Only AFTER active `N` has reached True Visual Ready, settled >=1200ms, AND holds
        //    healthy FPS (>=42 FPS, or 2500ms fallback), recycle a spare slot to prewarm `N+1`.
        if active_is_warm {
            self.active_ready_at.get_or_insert_with(Instant::now);
            self.schedule_staggered_prewarm(cx);
            if self.can_start_neighbor_prewarm() {
                if let Some(ref next) = next_item {
                    if let Some(slot) = self.wk_pool.get_mut(&next.id) {
                        if !slot.meta.warm_ready && !slot.is_prewarming {
                            slot.is_prewarming = true;
                            slot.handle.set_allow_first_responder(false);
                            slot.handle.force_set_media_suspended(true);
                            slot.handle
                                .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                            cx.notify();
                        }
                    } else if let Some(next_target @ ActiveStageTarget::Loopback(_)) =
                        self.resolve_stage_target_for_item(next, true)
                    {
                        if self.bind_or_recycle_wk_pool_slot(
                            window,
                            next,
                            &next_target,
                            bounds,
                            true,
                            false,
                            &keep_refs,
                            cx,
                        ) {
                            // Show honest "下屏预热中" indicator in top bar.
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    /// Processes native `WKWebView` events for a pooled slot. Returns `true` ONLY when UI state
    /// actually changed and warrants `cx.notify()` (suppressing background KVO render churn).
    #[cfg(target_os = "macos")]
    fn handle_wkwebview_slot_event(
        &mut self,
        slot_item_id: &str,
        is_active: bool,
        ev: WkWebViewEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        match ev {
            WkWebViewEvent::LoadingChanged { is_loading } => {
                if !is_loading {
                    let Some((is_hosted, already_warm)) = self
                        .wk_pool
                        .get(slot_item_id)
                        .map(|s| (s.meta.is_hosted, s.meta.warm_ready))
                    else {
                        return false;
                    };
                    if should_loading_finished_mark_warm_ready(is_hosted) {
                        // Third-party `HostedUrl` websites have no injected `tour_bridge_js`:
                        // navigation finish is their readiness signal.
                        if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                            slot.meta.warm_ready = true;
                            slot.is_prewarming = false;
                            if !is_active {
                                slot.meta.preloaded_paused = true;
                                slot.handle.set_allow_first_responder(false);
                                slot.handle.force_set_media_suspended(true);
                                slot.handle
                                    .set_scene_presentation(SceneSlotPresentation::Parked);
                            }
                        }
                        if is_active {
                            self.state.scene_ready = true;
                            self.state.stage_loading = false;
                            self.active_ready_at = Some(Instant::now());
                            self.pending_focus_claim = true;
                            self.native_sync_dirty = true;
                            self.schedule_staggered_prewarm(cx);
                            return true;
                        }
                        return false;
                    }
                    // Loopback `.fapp` / 3D scene: `didFinishNavigation` only means HTML arrived,
                    // NOT that `SHAPING EIGHT WORLDS` / Three.js / WebGL finished! NEVER mark
                    // `warm_ready`, NEVER reveal early, and NEVER send `SCENE_SUSPEND_JS` here!
                    if !is_active {
                        if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                            slot.handle.force_set_media_suspended(true);
                        }
                    } else if !already_warm {
                        self.schedule_active_stage_ready_fallback(
                            slot_item_id.to_string(),
                            self.state.active_slide_gen,
                            cx,
                        );
                    }
                    false
                } else if is_active && !self.active_slot_is_warm_ready() && !self.state.stage_loading
                {
                    self.state.stage_loading = true;
                    true
                } else {
                    false
                }
            }
            WkWebViewEvent::NavigationFailed { error, .. } => {
                if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = false;
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(error);
                    return true;
                }
                false
            }
            WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = false;
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.force_set_media_suspended(true);
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(reason);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Evaluates JS in the active live scene WebView on both macOS (`WKWebView`) and
    /// Linux/Windows (`CefEngineHost::send_cdp_async("Runtime.evaluate", ...)`).
    fn eval_scene_js(&self, js: &str) {
        let Some(active) = self.state.active_item() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if let Some(slot) = self.wk_pool.get(&active.id) {
            slot.handle.evaluate_js(js);
        }
        #[cfg(not(target_os = "macos"))]
        if let (Some(host), Some(slot)) = (self.cef_host.clone(), self.cef_pool.get(&active.id)) {
            Self::eval_js_on_cef_tab(host, slot.handle, js);
        }
    }

    // -------------------------------------------------------------------------
    // User Actions, Tour Controls, Performance & Navigation
    // -------------------------------------------------------------------------

    pub fn close_to_moments(&mut self, cx: &mut Context<Self>) {
        self.hide_native_surfaces(cx);
        cx.emit(ScenesWorkspaceEvent::CloseToMoments);
    }

    pub fn go_next_item(&mut self, cx: &mut Context<Self>) {
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        self.suspend_active_scene_media();
        if self.state.step_next() {
            self.transition_to_current_slide_with_spring(outgoing, 1, cx);
        }
    }

    pub fn go_prev_item(&mut self, cx: &mut Context<Self>) {
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        self.suspend_active_scene_media();
        if self.state.step_prev() {
            self.transition_to_current_slide_with_spring(outgoing, -1, cx);
        }
    }

    /// Processes a wheel-to-swipe gesture over the right Douyin rail or bottom dock (works even
    /// while playing a game in `Explore` mode!).
    pub fn handle_chrome_wheel_swipe(&mut self, delta_y: f32, cx: &mut Context<Self>) -> bool {
        if self.is_stage_occluded() {
            return false;
        }
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        if self.state.handle_wheel_step_with_mode(delta_y, true) {
            let dir = self.state.last_transition_dir;
            self.transition_to_current_slide_with_spring(outgoing, dir, cx);
            return true;
        }
        false
    }

    pub fn step_media_slide(&mut self, delta: i32, count: usize, cx: &mut Context<Self>) {
        if count <= 1 {
            return;
        }
        let cur = self.state.active_media_slide % count;
        self.state.active_media_slide = if delta >= 0 {
            (cur + 1) % count
        } else if cur == 0 {
            count - 1
        } else {
            cur - 1
        };
        cx.notify();
    }

    pub fn toggle_caption_expanded(&mut self, cx: &mut Context<Self>) {
        let was_occluded = self.is_stage_occluded();
        self.state.caption_expanded = !self.state.caption_expanded;
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        cx.notify();
    }

    pub fn close_caption_expanded(&mut self, cx: &mut Context<Self>) {
        if !self.state.caption_expanded {
            return;
        }
        let was_occluded = self.is_stage_occluded();
        self.state.caption_expanded = false;
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        cx.notify();
    }

    pub fn toggle_playback_mode(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene() else {
            return;
        };
        if scene.video_url.is_none() {
            return;
        }
        self.state.playback_mode = match self.state.playback_mode {
            CodeScenePlaybackMode::CodeScene => CodeScenePlaybackMode::Video,
            CodeScenePlaybackMode::Video => CodeScenePlaybackMode::CodeScene,
        };
        self.loaded_stage_url.clear();
        self.sync_active_stage(cx);
        cx.notify();
    }

    /// Cycles adaptive WebGL2 Governor performance tier (`Auto -> Turbo -> Extreme -> Crisp`) live,
    /// updates proactive AOT pre-prepare DPR mode, and returns keyboard focus straight back to the game.
    pub fn cycle_perf_tier(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.state.perf_tier = self.state.perf_tier.next_cycle();
        if let Some(ref srv) = self.runtime_server {
            srv.set_active_dpr_mode(scene_perf_tier_to_dpr_mode(self.state.perf_tier));
        }
        let js = build_scene_set_dpr_js(self.state.perf_tier.as_dpr_param());
        self.eval_scene_js(&js);
        self.focus_active_stage_surface(window, cx);
    }

    pub fn toggle_keycaps_visible(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.state.keycaps_visible = !self.state.keycaps_visible;
        self.focus_active_stage_surface(window, cx);
    }

    pub fn toggle_cinema_mode(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.state.cinema_mode = !self.state.cinema_mode;
        self.focus_active_stage_surface(window, cx);
    }

    /// Pauses any active guided camera tour and hands full mouse/wheel/keyboard interaction over
    /// to the 3D scene or plugin.
    pub fn pause_tour_and_interact(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = SceneInteractionMode::Explore;
        self.state.tour_state = TourPlaybackState::Interactive;
        self.state.is_paused = false;
        if self.state.native_engine_enabled {
            self.native_world_stage.set_auto_tour(false);
            cx.notify();
            return;
        }
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){if(typeof window.__FABUSHI_SCENE_HOST__.interact==='function'){window.__FABUSHI_SCENE_HOST__.interact();}else{window.__FABUSHI_SCENE_HOST__.command('tour_pause');window.__FABUSHI_SCENE_HOST__.setInteractionMode('explore');}}",
        );
        self.focus_active_stage_surface(None, cx);
    }

    /// Resumes the guided camera tour and returns to swipe-friendly `Browse` mode.
    pub fn resume_tour(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = SceneInteractionMode::Browse;
        self.state.tour_state = TourPlaybackState::Playing;
        self.state.is_paused = false;
        if self.state.native_engine_enabled {
            self.native_world_stage.set_auto_tour(true);
            self.ensure_native_world_tick_loop(cx);
            cx.notify();
            return;
        }
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){window.__FABUSHI_SCENE_HOST__.setInteractionMode('browse');window.__FABUSHI_SCENE_HOST__.command('tour_resume');}",
        );
        cx.notify();
    }

    /// Restarts the guided camera tour from `t = 0`.
    pub fn restart_tour(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = SceneInteractionMode::Browse;
        self.state.tour_state = TourPlaybackState::Playing;
        self.state.is_paused = false;
        if self.state.native_engine_enabled {
            self.reset_native_world_camera(cx);
            return;
        }
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){window.__FABUSHI_SCENE_HOST__.setInteractionMode('browse');window.__FABUSHI_SCENE_HOST__.command('tour_restart');}",
        );
        cx.notify();
    }

    /// Toggles WebAudio + native media mute across the active live stage (including `HostedUrl`).
    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.state.is_muted = !self.state.is_muted;
        let muted = self.state.is_muted;
        #[cfg(target_os = "macos")]
        if let Some(active) = self.state.active_item() {
            if let Some(slot) = self.wk_pool.get(&active.id) {
                slot.handle.force_set_media_suspended(muted);
            }
        }
        self.eval_scene_js(&build_scene_set_muted_js(muted));
        cx.notify();
    }

    pub fn toggle_mute_and_refocus(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.toggle_mute(cx);
        self.focus_active_stage_surface(window, cx);
    }

    pub fn toggle_interaction_mode(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = match self.state.interaction_mode {
            SceneInteractionMode::Browse => SceneInteractionMode::Explore,
            SceneInteractionMode::Explore => SceneInteractionMode::Browse,
        };
        if self.state.tour_supported {
            self.state.tour_state = match self.state.interaction_mode {
                SceneInteractionMode::Explore => TourPlaybackState::Interactive,
                SceneInteractionMode::Browse => TourPlaybackState::Playing,
            };
        }
        if self.state.native_engine_enabled {
            let browse = self.state.interaction_mode == SceneInteractionMode::Browse;
            self.native_world_stage.set_auto_tour(browse);
            if browse {
                self.ensure_native_world_tick_loop(cx);
            }
            cx.notify();
            return;
        }
        let mode_str = self.state.interaction_mode.as_str();
        self.eval_scene_js(&format!(
            "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.setInteractionMode('{mode_str}');"
        ));
        if self.state.interaction_mode == SceneInteractionMode::Explore {
            self.focus_active_stage_surface(None, cx);
        } else {
            cx.notify();
        }
    }

    pub fn send_scene_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        match cmd {
            "toggle_pause" | "tour_toggle" => self.state.is_paused = !self.state.is_paused,
            "replay" | "restart" | "tour_restart" => self.state.is_paused = false,
            "explore" | "interact" => {
                self.state.interaction_mode = SceneInteractionMode::Explore;
                if self.state.tour_supported {
                    self.state.tour_state = TourPlaybackState::Interactive;
                }
            }
            "browse" => {
                self.state.interaction_mode = SceneInteractionMode::Browse;
            }
            _ => {}
        }
        if self.state.native_engine_enabled {
            match cmd {
                "replay" | "restart" | "tour_restart" => {
                    self.reset_native_world_camera(cx);
                    return;
                }
                "explore" | "interact" => self.native_world_stage.set_auto_tour(false),
                "browse" => {
                    self.native_world_stage.set_auto_tour(true);
                    self.ensure_native_world_tick_loop(cx);
                }
                "toggle_pause" | "tour_toggle" => {
                    if !self.state.is_paused {
                        self.ensure_native_world_tick_loop(cx);
                    }
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if let Ok(cmd_lit) = serde_json::to_string(cmd) {
            self.eval_scene_js(&format!(
                "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command({cmd_lit});"
            ));
        }
        cx.notify();
    }

    pub fn emit_open_bot_chat(
        &mut self,
        actor_id: String,
        bot_id: Option<i64>,
        display_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.hide_native_surfaces(cx);
        cx.emit(ScenesWorkspaceEvent::OpenBotChat {
            actor_id,
            bot_id,
            display_name,
        });
    }

    pub fn emit_open_book(&mut self, creation_id: String, cx: &mut Context<Self>) {
        cx.emit(ScenesWorkspaceEvent::OpenBook { creation_id });
    }

    pub fn emit_launch_game(&mut self, game_id: String, cx: &mut Context<Self>) {
        cx.emit(ScenesWorkspaceEvent::LaunchGame { game_id });
    }

    pub fn handle_like_click(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.state.toggle_active_like_local() {
            if self.is_authenticated {
                cx.emit(ScenesWorkspaceEvent::ToggleLike {
                    item_id: item.id,
                    payload: item.payload,
                });
            }
            self.focus_active_stage_surface(None, cx);
        }
    }

    pub fn handle_bookmark_click(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.state.toggle_active_bookmark_local() {
            if self.is_authenticated {
                cx.emit(ScenesWorkspaceEvent::ToggleBookmark {
                    item_id: item.id,
                    payload: item.payload,
                });
            }
            self.focus_active_stage_surface(None, cx);
        }
    }

    pub fn handle_share_click(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.active_item() else {
            return;
        };
        let url = item
            .code_scene()
            .and_then(|s| s.source_repo_url.clone().or_else(|| s.video_url.clone()));
        let summary = if item.description.trim().is_empty() {
            item.title.clone()
        } else {
            format!("{} — {}", item.title, item.description)
        };
        if let Some(ref u) = url {
            cx.write_to_clipboard(ClipboardItem::new_string(u.clone()));
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(summary.clone()));
        }
        cx.emit(ScenesWorkspaceEvent::ShareItemToChat {
            item_id: item.id,
            title: item.title,
            summary,
            url,
        });
    }

    pub fn handle_report_click(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.active_item() else {
            return;
        };
        let (domain, target_id) = item.moderation_domain_and_target();
        cx.emit(ScenesWorkspaceEvent::ReportItem {
            domain,
            target_id,
            title: item.title,
        });
    }

    pub fn open_external_url(&mut self, url: String, cx: &mut Context<Self>) {
        cx.emit(ScenesWorkspaceEvent::OpenExternalUrl(url));
    }

    pub fn open_comments_drawer(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.active_item() else {
            return;
        };
        let was_occluded = self.is_stage_occluded();
        self.state.comments_drawer_open = true;
        self.state.caption_expanded = false;
        self.state.active_input = SceneInputField::None;
        self.apply_native_occlusion_transition(was_occluded, true, self.popover_passthrough);
        if let Some(scene) = item.code_scene() {
            self.state.comments_loading = true;
            cx.emit(ScenesWorkspaceEvent::LoadComments {
                scene_id: scene.id.clone(),
            });
        } else {
            self.state.comments_loading = false;
            self.state.comments.clear();
        }
        cx.notify();
    }

    pub fn close_comments_drawer(&mut self, cx: &mut Context<Self>) {
        let was_occluded = self.is_stage_occluded();
        self.state.comments_drawer_open = false;
        self.state.active_input = SceneInputField::None;
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        cx.notify();
    }

    pub fn open_publish_modal(&mut self, cx: &mut Context<Self>) {
        let was_occluded = self.is_stage_occluded();
        self.state.publish_modal_open = true;
        self.state.comments_drawer_open = false;
        self.state.caption_expanded = false;
        self.state.publish_draft.error_message = None;
        self.apply_native_occlusion_transition(was_occluded, true, self.popover_passthrough);
        cx.notify();
    }

    pub fn close_publish_modal(&mut self, cx: &mut Context<Self>) {
        let was_occluded = self.is_stage_occluded();
        self.state.publish_modal_open = false;
        self.state.active_input = SceneInputField::None;
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        cx.notify();
    }

    pub fn submit_publish_draft(&mut self, cx: &mut Context<Self>) {
        if self.state.publish_draft.submitting {
            return;
        }
        let default_author = self
            .state
            .publish_draft
            .selected_actor_id
            .as_deref()
            .and_then(|aid| {
                self.state
                    .available_publish_identities
                    .iter()
                    .find(|i| i.actor_id == aid)
                    .map(|i| i.display_name.clone())
            })
            .unwrap_or_else(|| "Fabushi Creator".to_string());

        match self.state.publish_draft.target_mode {
            PublishTargetMode::InteractivePlugin => {
                match self
                    .state
                    .publish_draft
                    .build_interactive_package_input(&default_author)
                {
                    Ok(input) => {
                        let also_publish_to_market =
                            self.state.publish_draft.also_publish_to_market;
                        self.state.publish_draft.submitting = true;
                        self.state.publish_draft.error_message = None;
                        cx.emit(ScenesWorkspaceEvent::PublishInteractivePlugin {
                            input,
                            also_publish_to_market,
                        });
                        cx.notify();
                    }
                    Err(msg) => {
                        self.state.publish_draft.error_message = Some(msg);
                        cx.notify();
                    }
                }
            }
            PublishTargetMode::OnlineWebGame => {
                match self
                    .state
                    .publish_draft
                    .build_hosted_web_manifest(&default_author)
                {
                    Ok(manifest) => {
                        let also_publish_to_market =
                            self.state.publish_draft.also_publish_to_market;
                        self.state.publish_draft.submitting = true;
                        self.state.publish_draft.error_message = None;
                        cx.emit(ScenesWorkspaceEvent::PublishHostedWebGame {
                            manifest,
                            also_publish_to_market,
                        });
                        cx.notify();
                    }
                    Err(msg) => {
                        self.state.publish_draft.error_message = Some(msg);
                        cx.notify();
                    }
                }
            }
            PublishTargetMode::CodeScene => {
                if !self.is_authenticated {
                    cx.emit(ScenesWorkspaceEvent::RequireAuth {
                        zh_reason: "登录后即可发布云端代码场景",
                        en_reason: "Sign in to publish a cloud code scene",
                    });
                    return;
                }
                match self.state.publish_draft.build_request() {
                    Ok(req) => {
                        self.state.publish_draft.submitting = true;
                        self.state.publish_draft.error_message = None;
                        cx.emit(ScenesWorkspaceEvent::PublishScene(req));
                        cx.notify();
                    }
                    Err(msg) => {
                        self.state.publish_draft.error_message = Some(msg);
                        cx.notify();
                    }
                }
            }
        }
    }

    pub fn submit_comment_draft(&mut self, cx: &mut Context<Self>) {
        let body = self.state.comment_draft.trim().to_string();
        if body.is_empty() {
            return;
        }
        if !self.is_authenticated {
            cx.emit(ScenesWorkspaceEvent::RequireAuth {
                zh_reason: "登录后即可发表评论",
                en_reason: "Sign in to post a comment",
            });
            return;
        }
        let Some(scene_id) = self.state.active_scene().map(|s| s.id) else {
            return;
        };
        self.state.comment_draft.clear();
        cx.emit(ScenesWorkspaceEvent::SubmitComment { scene_id, body });
        cx.notify();
    }

    pub fn focus_input(
        &mut self,
        field: SceneInputField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.active_input = field;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn active_input_buffer_mut(&mut self) -> Option<&mut String> {
        match self.state.active_input {
            SceneInputField::None => None,
            SceneInputField::CommentDraft => Some(&mut self.state.comment_draft),
            SceneInputField::PublishTitle => Some(&mut self.state.publish_draft.title),
            SceneInputField::PublishSubtitle => Some(&mut self.state.publish_draft.subtitle),
            SceneInputField::PublishDescription => Some(&mut self.state.publish_draft.description),
            SceneInputField::PublishTags => Some(&mut self.state.publish_draft.tags_csv),
            SceneInputField::PublishHtml => Some(&mut self.state.publish_draft.html_bundle),
            SceneInputField::PublishLaunchUrl => Some(&mut self.state.publish_draft.launch_url),
            SceneInputField::PublishVideoUrl => Some(&mut self.state.publish_draft.video_url),
            SceneInputField::PublishRepoUrl => Some(&mut self.state.publish_draft.source_repo_url),
        }
    }

    /// Game-safe keyboard dispatcher:
    /// - Never hijacks Arrow/WASD/Space/J/K/R/T/G/E when a playable game or `Explore` mode is active.
    /// - Always supports unambiguous feed navigation via `PageUp`/`PageDown`, `[` / `]`, and
    ///   `Cmd/Ctrl + ↑/↓`.
    pub fn handle_key_event(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if self.state.active_input != SceneInputField::None {
            if key == "escape" {
                self.state.active_input = SceneInputField::None;
                cx.notify();
                return true;
            }
            if key == "enter" {
                if self.state.active_input == SceneInputField::CommentDraft {
                    self.submit_comment_draft(cx);
                    return true;
                }
                if self.state.active_input == SceneInputField::PublishHtml {
                    if let Some(buf) = self.active_input_buffer_mut() {
                        buf.push('\n');
                    }
                    cx.notify();
                    return true;
                }
                return true;
            }
            if key == "backspace" {
                if let Some(buf) = self.active_input_buffer_mut() {
                    pop_last_char(buf);
                }
                cx.notify();
                return true;
            }
            if (mods.platform || mods.control) && key.eq_ignore_ascii_case("v") {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let multiline = self.state.active_input == SceneInputField::PublishHtml;
                        let clean = sanitize_paste_text(&text, multiline);
                        if let Some(buf) = self.active_input_buffer_mut() {
                            buf.push_str(&clean);
                        }
                        cx.notify();
                    }
                }
                return true;
            }
            if !mods.platform && !mods.control && !mods.alt {
                if let Some(ref ch) = event.keystroke.key_char {
                    if !ch.is_empty() && !ch.chars().all(char::is_control) {
                        if let Some(buf) = self.active_input_buffer_mut() {
                            buf.push_str(ch);
                        }
                        cx.notify();
                        return true;
                    }
                }
            }
            return false;
        }

        let active_item = self.state.active_item();
        let protect_game_keys = !self.state.is_active_passive_cinema()
            && active_item
                .as_ref()
                .is_some_and(|it| it.should_protect_game_keys(self.state.interaction_mode));

        if key == "escape" {
            if self.state.publish_modal_open {
                self.close_publish_modal(cx);
                return true;
            }
            if self.state.comments_drawer_open {
                self.close_comments_drawer(cx);
                return true;
            }
            if self.state.caption_expanded {
                self.close_caption_expanded(cx);
                return true;
            }
            if self.state.cinema_mode {
                self.state.cinema_mode = false;
                cx.notify();
                return true;
            }
            // Do not hijack `Escape` from playable games (games use Esc to pause/release pointer lock).
            if protect_game_keys {
                return false;
            }
            self.close_to_moments(cx);
            return true;
        }

        // Unambiguous feed switching shortcuts (conflict-free in both Browse & Explore gameplay):
        // `PageDown` / `PageUp`, `[` / `]`, or `Cmd/Ctrl + Down/Up`.
        if !mods.alt {
            if (mods.platform || mods.control) && !mods.shift {
                if key == "down" {
                    self.go_next_item(cx);
                    return true;
                }
                if key == "up" {
                    self.go_prev_item(cx);
                    return true;
                }
            }
            if !mods.platform && !mods.control {
                match key {
                    "pagedown" | "]" => {
                        self.go_next_item(cx);
                        return true;
                    }
                    "pageup" | "[" => {
                        self.go_prev_item(cx);
                        return true;
                    }
                    _ => {}
                }
            }
        }

        // Protect ALL gameplay & camera-control keys (`Arrow*`, `WASD`, `Space`, `J`/`K`/`R`/`T`/`G`/`E`)
        // whenever a playable game or `Explore` mode is active!
        if protect_game_keys {
            return false;
        }

        // Non-game pure `Browse` auto-tour scene: allow plain `Up`/`Down` to swipe cleanly.
        if !mods.platform && !mods.control && !mods.alt {
            match key {
                "down" => {
                    self.go_next_item(cx);
                    return true;
                }
                "up" => {
                    self.go_prev_item(cx);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    // -------------------------------------------------------------------------
    // Server Sync Callbacks
    // -------------------------------------------------------------------------

    pub fn apply_server_scenes(&mut self, scenes: Vec<CodeSceneDto>, cx: &mut Context<Self>) {
        self.state.merge_server_scenes(scenes);
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn apply_server_engagement(
        &mut self,
        eng: &SceneEngagementResponse,
        cx: &mut Context<Self>,
    ) {
        self.state.apply_engagement(eng);
        cx.notify();
    }

    pub fn apply_server_comments(
        &mut self,
        comments: Vec<CodeSceneCommentDto>,
        cx: &mut Context<Self>,
    ) {
        self.state.comments = comments;
        self.state.comments_loading = false;
        cx.notify();
    }

    pub fn on_comment_created(
        &mut self,
        comment: CodeSceneCommentDto,
        comments_count: i64,
        cx: &mut Context<Self>,
    ) {
        if let Some(scene) = self
            .state
            .all_scenes
            .iter_mut()
            .find(|s| s.id == comment.scene_id)
        {
            scene.comments_count = comments_count;
            self.state.invalidate_visible_cache();
        }
        self.state.comments.insert(0, comment);
        cx.notify();
    }

    pub fn on_scene_published(
        &mut self,
        scene: CodeSceneDto,
        html_bundle: String,
        cx: &mut Context<Self>,
    ) {
        let was_occluded = self.is_stage_occluded();
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.reset_keeping_identity();
        self.state.publish_modal_open = false;
        self.state.active_input = SceneInputField::None;
        self.register_dynamic_bundle(
            &scene.id,
            DynamicSceneRegistration {
                slug: scene.slug.clone(),
                title: scene.title.clone(),
                html_bundle,
                video_url: scene.video_url.clone(),
                cover_image_url: scene.cover_image_url.clone(),
            },
            cx,
        );
        self.state.upsert_and_focus_scene(scene);
        self.loaded_stage_url.clear();
        self.pending_focus_claim = true;
        let now_occluded = self.is_stage_occluded();
        self.apply_native_occlusion_transition(was_occluded, now_occluded, self.popover_passthrough);
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn on_publish_failed(&mut self, err: String, cx: &mut Context<Self>) {
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.error_message = Some(err);
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // World-Class Douyin / TikTok Swipe Feed UI Renderers
    // -------------------------------------------------------------------------

    fn render_top_progress_hairline(&self, visible_count: usize, active_idx: usize) -> AnyElement {
        let frac = if visible_count > 0 {
            (((active_idx + 1) as f32) / (visible_count as f32)).clamp(0.02, 1.0)
        } else {
            0.0
        };
        div()
            .id("scenes-top-progress-bar")
            .h(px(2.0))
            .w_full()
            .flex_shrink_0()
            .bg(rgba(0xFFFFFF10))
            .child(
                div()
                    .h_full()
                    .w(relative(frac))
                    .bg(rgb(0xFE2C55)),
            )
            .into_any_element()
    }

    fn render_cinema_exit_strip(
        &self,
        active_item: Option<&ImmersiveFeedItem>,
        visible_count: usize,
        active_idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let title = active_item
            .map(|i| format!("{} {}", i.icon_emoji(), i.title))
            .unwrap_or_else(|| tr_str(lang, "影院专注模式", "Cinema Focus Mode").to_string());
        div()
            .id("scenes-cinema-top-strip")
            .h(px(30.0))
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .bg(rgb(0x05060B))
            .border_b_1()
            .border_color(rgba(0xFFFFFF10))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => -f32::from(p.y),
                    ScrollDelta::Lines(l) => -l.y * 42.0,
                };
                if this.handle_chrome_wheel_swipe(dy, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x94A3B8))
                    .child(title),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(visible_count > 1, |row| {
                        row.child(
                            div()
                                .id("scenes-cinema-prev-btn")
                                .px(px(7.0))
                                .h(px(20.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF10))
                                .hover(|s| s.bg(rgba(0xFFFFFF20)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(10.5))
                                .text_color(rgb(0xE2E8F0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.go_prev_item(cx)),
                                )
                                .child("↑"),
                        )
                        .child(
                            div()
                                .id("scenes-cinema-next-btn")
                                .px(px(7.0))
                                .h(px(20.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF10))
                                .hover(|s| s.bg(rgba(0xFFFFFF20)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(10.5))
                                .text_color(rgb(0xE2E8F0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.go_next_item(cx)),
                                )
                                .child("↓"),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(0x64748B))
                                .child(format!("{}/{}", active_idx + 1, visible_count)),
                        )
                    })
                    .child(
                        div()
                            .id("scenes-cinema-exit-btn")
                            .px(px(9.0))
                            .h(px(20.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFE2C5530))
                            .hover(|s| s.bg(rgba(0xFE2C5555)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFDA4AF))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_cinema_mode(Some(window), cx);
                            }))
                            .child(tr_str(lang, "退出专注 (Esc)", "Exit Focus (Esc)")),
                    ),
            )
            .into_any_element()
    }

    fn render_slim_top_bar(
        &self,
        active_item: Option<&ImmersiveFeedItem>,
        visible_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let active_idx = self.state.active_index;
        let native_mode = self.state.native_engine_enabled;
        let is_hosted = active_item.is_some_and(ImmersiveFeedItem::is_hosted_url_plugin);
        let can_toggle_native = active_item.is_some() && !is_hosted;
        let next_prewarm_status = if native_mode {
            NextSlotPrewarmStatus::Idle
        } else {
            self.next_slot_prewarm_status()
        };

        let (icon_str, title_str, kind_badge) = if let Some(item) = active_item {
            (
                item.icon_emoji().to_string(),
                item.title.clone(),
                Some(item.kind_badge(lang)),
            )
        } else {
            (
                "✨".to_string(),
                tr_str(
                    lang,
                    "刷一刷 · 互动插件与 3D 世界",
                    "Swipe · Interactive Plugins & 3D Worlds",
                )
                .to_string(),
                None,
            )
        };

        // Compact real-time Governor / Native 120Hz HUD telemetry pill.
        let telemetry_badge: Option<(u32, String)> = if native_mode {
            let text = if let Some(t) = self.native_world_stage.telemetry() {
                format!(
                    "Native 120Hz · {:.0} FPS · {:.1}ms · Boot {:.1}ms",
                    t.estimated_fps.max(1.0),
                    t.render_us as f32 / 1000.0,
                    t.boot_latency_ms
                )
            } else {
                "Native 120Hz".to_string()
            };
            Some((0x25F4EE, text))
        } else if self.state.scene_ready && !is_hosted {
            if let Some(fps) = self.state.displayed_fps() {
                let dot_rgb = if fps >= 50 {
                    0x34D399
                } else if fps >= 35 {
                    0xFBBF24
                } else {
                    0xFB7185
                };
                let mut parts = vec![format!("{fps} FPS")];
                if let Some(ms) = self
                    .state
                    .live_frame_ms
                    .filter(|v| v.is_finite() && *v > 0.0)
                {
                    parts.push(format!("{ms:.1}ms"));
                }
                if let Some(drs) = self.state.effective_drs_scale() {
                    parts.push(format!("DRS {drs:.2}x"));
                }
                Some((dot_rgb, parts.join(" · ")))
            } else {
                None
            }
        } else {
            None
        };

        div()
            .id("scenes-slim-top-bar")
            .h(px(42.0))
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .bg(rgb(0x06070C))
            .border_b_1()
            .border_color(rgba(0xFFFFFF12))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                // Left: Current plugin emoji + title + interactive asset kind pill
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_shrink_0().text_size(px(15.0)).child(icon_str))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(title_str),
                    )
                    .when_some(kind_badge, |row, badge| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFE2C5524))
                                .border_1()
                                .border_color(rgba(0xFE2C5566))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFDA4AF))
                                .child(badge),
                        )
                    }),
            )
            .child(
                // Right: Live Governor / Native 120Hz HUD + Native Engine Toggle + Prewarm + Counter + Publish
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .when_some(telemetry_badge, |row, (dot_rgb, label)| {
                        row.child(
                            div()
                                .id("scenes-governor-telemetry-pill")
                                .px(px(8.5))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(if native_mode {
                                    rgba(0x25F4EE18)
                                } else {
                                    rgba(0xFFFFFF0D)
                                })
                                .border_1()
                                .border_color(if native_mode {
                                    rgba(0x25F4EE55)
                                } else {
                                    rgba(0xFFFFFF18)
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(rgb(dot_rgb)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if native_mode {
                                            rgb(0x5EEAD4)
                                        } else {
                                            rgb(0xE2E8F0)
                                        })
                                        .child(label),
                                ),
                        )
                    })
                    .when(can_toggle_native, |row| {
                        row.child(
                            div()
                                .id("scenes-native-engine-toggle-btn")
                                .px(px(9.0))
                                .h(px(26.0))
                                .rounded(px(999.0))
                                .bg(if native_mode {
                                    rgba(0x25F4EE2B)
                                } else {
                                    rgba(0xFFFFFF10)
                                })
                                .border_1()
                                .border_color(if native_mode {
                                    rgba(0x25F4EE88)
                                } else {
                                    rgba(0xFFFFFF1E)
                                })
                                .hover(|s| s.bg(rgba(0x25F4EE38)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if native_mode {
                                    rgb(0x5EEAD4)
                                } else {
                                    rgb(0xCBD5E1)
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_native_engine_mode(cx);
                                }))
                                .child(if native_mode {
                                    tr_str(lang, "⚡ 原生引擎 · 切 WebGL2", "⚡ Native · WebGL2")
                                } else {
                                    tr_str(lang, "⚡ 原生引擎", "⚡ Native Engine")
                                }),
                        )
                    })
                    .when(next_prewarm_status == NextSlotPrewarmStatus::Ready, |row| {
                        row.child(
                            div()
                                .id("scenes-next-prewarm-indicator")
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(rgba(0x10B9811E))
                                .border_1()
                                .border_color(rgba(0x10B98155))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(rgb(0x34D399)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0x6EE7B7))
                                        .child(tr_str(lang, "下屏已预热", "Next Ready")),
                                ),
                        )
                    })
                    .when(
                        next_prewarm_status == NextSlotPrewarmStatus::Prewarming,
                        |row| {
                            row.child(
                                div()
                                    .id("scenes-next-prewarming-indicator")
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded(px(999.0))
                                    .bg(rgba(0xF59E0B1A))
                                    .border_1()
                                    .border_color(rgba(0xF59E0B48))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(rgb(0xFBBF24)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xFDE68A))
                                            .child(tr_str(lang, "下屏预热中", "Warming Next")),
                                    ),
                            )
                        },
                    )
                    .when(visible_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(8.5))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF0D))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xCBD5E1))
                                .child(format!("{}/{}", active_idx + 1, visible_count)),
                        )
                    })
                    .child(
                        div()
                            .id("scenes-publish-open-btn")
                            .px(px(11.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgb(0xFE2C55))
                            .hover(|s| s.bg(rgb(0xE11D48)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_publish_modal(cx);
                            }))
                            .child(tr_str(lang, "+ 发布", "+ Publish")),
                    ),
            )
            .into_any_element()
    }

    fn render_right_douyin_rail(
        &self,
        item: &ImmersiveFeedItem,
        visible_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let liked = item.is_liked;
        let bookmarked = item.is_bookmarked;
        let actor_id = item.author.actor_id.clone();
        let bot_id = item.author.bot_id;
        let display_name = Some(item.author.display_name.clone()).filter(|s| !s.trim().is_empty());
        let is_code_scene = item.code_scene().is_some();

        let action_btn = |id: &'static str,
                          icon: IconName,
                          icon_color: u32,
                          bg_rgba: u32,
                          label: String| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.0))
                .child(
                    div()
                        .id(id)
                        .w(px(42.0))
                        .h(px(42.0))
                        .rounded_full()
                        .bg(rgba(bg_rgba))
                        .hover(|s| s.bg(rgba(0xFFFFFF28)))
                        .border_1()
                        .border_color(rgba(0xFFFFFF18))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(svg().path(icon.path()).size(px(19.0)).text_color(rgb(icon_color))),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xCBD5E1))
                        .child(label),
                )
        };

        div()
            .id("scenes-douyin-right-rail")
            .w(px(68.0))
            .h_full()
            .flex_shrink_0()
            .py(px(14.0))
            .bg(rgb(0x06070C))
            .border_l_1()
            .border_color(rgba(0xFFFFFF10))
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => -f32::from(p.y),
                    ScrollDelta::Lines(l) => -l.y * 42.0,
                };
                if this.handle_chrome_wheel_swipe(dy, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                // Top: Matched crisp Up/Down vertical switch buttons + PgUp/PgDn hint
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(7.0))
                    .when(visible_count > 1, |el| {
                        el.child(
                            div()
                                .id("scenes-switch-prev-btn")
                                .w(px(38.0))
                                .h(px(38.0))
                                .rounded_full()
                                .bg(rgba(0xFFFFFF12))
                                .hover(|s| s.bg(rgba(0xFE2C5544)))
                                .border_1()
                                .border_color(rgba(0xFFFFFF20))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.go_prev_item(cx);
                                    }),
                                )
                                .child(
                                    svg()
                                        .path(IconName::UpvoteArrow.path())
                                        .size(px(17.0))
                                        .text_color(rgb(0xFFFFFF)),
                                ),
                        )
                        .child(
                            div()
                                .id("scenes-switch-next-btn")
                                .w(px(38.0))
                                .h(px(38.0))
                                .rounded_full()
                                .bg(rgba(0xFFFFFF12))
                                .hover(|s| s.bg(rgba(0xFE2C5544)))
                                .border_1()
                                .border_color(rgba(0xFFFFFF20))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.go_next_item(cx);
                                    }),
                                )
                                .child(
                                    svg()
                                        .path(IconName::DownvoteArrow.path())
                                        .size(px(17.0))
                                        .text_color(rgb(0xFFFFFF)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(9.0))
                                .text_color(rgb(0x64748B))
                                .child("PgUp/Dn"),
                        )
                    }),
            )
            .child(
                // Bottom: Publishing Bot Avatar + Like + Controls/Comments + Bookmark + Share + Report
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(13.0))
                    .child(
                        div()
                            .id("scenes-rail-author-avatar")
                            .relative()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.emit_open_bot_chat(
                                    actor_id.clone(),
                                    bot_id,
                                    display_name.clone(),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .rounded_full()
                                    .p(px(2.0))
                                    .border_2()
                                    .border_color(if item.author.is_bot {
                                        rgb(0x38BDF8)
                                    } else {
                                        rgb(0xFFFFFF)
                                    })
                                    .child(render_immersive_author_avatar(&item.author, 42.0)),
                            )
                            .when(item.author.is_bot, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .bottom(px(-5.0))
                                        .left_0()
                                        .right_0()
                                        .flex()
                                        .justify_center()
                                        .child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(999.0))
                                                .bg(rgb(0x0284C7))
                                                .text_size(px(8.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .child("BOT"),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_like_click(cx);
                                }),
                            )
                            .child(action_btn(
                                "scenes-action-like",
                                IconName::HeartReaction,
                                if liked { 0xFE2C55 } else { 0xF8FAFC },
                                if liked { 0xFE2C5530 } else { 0xFFFFFF14 },
                                format_scene_count(item.likes_count as i64),
                            )),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.open_comments_drawer(cx);
                                }),
                            )
                            .child(action_btn(
                                "scenes-action-comment",
                                IconName::CommunityThread,
                                0xF8FAFC,
                                0xFFFFFF14,
                                if is_code_scene {
                                    format_scene_count(item.comments_count as i64)
                                } else {
                                    tr_str(lang, "攻略", "Guide").to_string()
                                },
                            )),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_bookmark_click(cx);
                                }),
                            )
                            .child(action_btn(
                                "scenes-action-bookmark",
                                IconName::Bookmark,
                                if bookmarked { 0xFBBF24 } else { 0xF8FAFC },
                                if bookmarked { 0xFBBF242E } else { 0xFFFFFF14 },
                                if item.bookmarks_count > 0 {
                                    format_scene_count(item.bookmarks_count as i64)
                                } else {
                                    tr_str(lang, "收藏", "Save").to_string()
                                },
                            )),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_share_click(cx);
                                }),
                            )
                            .child(action_btn(
                                "scenes-action-share",
                                IconName::Forward,
                                0xF8FAFC,
                                0xFFFFFF14,
                                tr_str(lang, "分享", "Share").to_string(),
                            )),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_report_click(cx);
                                }),
                            )
                            .child(action_btn(
                                "scenes-action-report",
                                IconName::ShieldMod,
                                0xFCA5A5,
                                0xEF444420,
                                tr_str(lang, "举报", "Report").to_string(),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_live_stage(&self, item: &ImmersiveFeedItem, cx: &mut Context<Self>) -> AnyElement {
        let native_mode = self.state.native_engine_enabled;
        let spring_active = self.swipe_spring.is_active();
        let incoming_offset_y = if spring_active {
            self.swipe_spring.incoming_offset_y_px()
        } else {
            0.0
        };
        let outgoing_layer = if spring_active {
            self.outgoing_slide_snapshot.as_ref().map(|snap| {
                render_outgoing_swipe_snapshot(
                    snap,
                    self.swipe_spring.outgoing_offset_y_px(),
                    self.swipe_spring.outgoing_opacity(),
                )
            })
        } else {
            None
        };

        if native_mode {
            return div()
                .id("scenes-fullscreen-live-stage")
                .size_full()
                .relative()
                .bg(rgb(0x04060D))
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top(px(incoming_offset_y))
                        .left_0()
                        .w_full()
                        .h_full()
                        .child(render_native_world_stage(self, item, cx)),
                )
                .when_some(outgoing_layer, |el, outgoing| el.child(outgoing))
                .into_any_element();
        }

        let show_native = self.should_display_native_webview();
        let has_ready_url = self.active_stage_target().is_some();
        let active_warm = self.active_slot_is_warm_ready();
        let stage_error = self.state.stage_error.clone();
        let show_cover_card = stage_error.is_some()
            || !has_ready_url
            || (!active_warm && self.state.stage_loading)
            || (cfg!(target_os = "macos") && spring_active);
        let download_hint = item
            .ui_plugin_app_id()
            .and_then(|aid| self.state.plugin_download_status.get(aid))
            .cloned();
        let cover_image = if show_cover_card {
            self.resolve_item_cover_image(item)
        } else {
            None
        };

        #[cfg(target_os = "macos")]
        let freeze_img = if self.is_stage_occluded() {
            self.wkwebview_freeze_image.clone()
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let freeze_img: Option<Arc<RenderImage>> = None;

        let entity = cx.entity().clone();

        div()
            .id("scenes-fullscreen-live-stage")
            .size_full()
            .relative()
            .bg(rgb(0x05060B))
            .overflow_hidden()
            .when_some(freeze_img, |el, img_handle| {
                el.child(
                    img(ImageSource::Render(img_handle))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
            })
            .when(cfg!(not(target_os = "macos")) && !is_headless_test_env(), |el| {
                let entity_for_height = entity.clone();
                el.child(
                    canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, _, cx| {
                            let h = f32::from(bounds.size.height);
                            if h.is_finite() && h > 40.0 {
                                entity_for_height.update(cx, |this, _| {
                                    this.latest_stage_height_px = h;
                                });
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .when(cfg!(not(target_os = "macos")) && stage_error.is_none(), |el| {
                if let Some(ref cef_surf) = self.cef_surface {
                    el.child(
                        div()
                            .absolute()
                            .top(px(incoming_offset_y))
                            .left_0()
                            .w_full()
                            .h_full()
                            .child(cef_surf.clone()),
                    )
                } else {
                    el
                }
            })
            .when(show_cover_card, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(incoming_offset_y))
                        .left_0()
                        .w_full()
                        .h_full()
                        .child(render_code_scene_status_overlay(
                            self,
                            item,
                            cover_image,
                            download_hint.as_deref(),
                            stage_error.as_deref(),
                            cx,
                        )),
                )
            })
            .when_some(outgoing_layer, |el, outgoing| el.child(outgoing))
            .when(
                cfg!(target_os = "macos") && !is_headless_test_env(),
                |el| {
                    let entity_for_canvas = entity.clone();
                    el.child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, cx| {
                                // NEVER mutate AppKit NSView hierarchy (`addSubview:`, `setFrame:`,
                                // `initWithFrame:`, `removeFromSuperview`) synchronously inside
                                // GPUI's `paint()` pass! Only record bounds and schedule a single
                                // deferred post-paint sync via `window.defer`.
                                #[cfg(target_os = "macos")]
                                {
                                    let should_defer = entity_for_canvas.update(cx, |this, _| {
                                        let h = f32::from(bounds.size.height);
                                        if h.is_finite() && h > 40.0 {
                                            this.latest_stage_height_px = h;
                                        }
                                        let bounds_changed =
                                            this.latest_stage_bounds.is_none_or(|prev| {
                                                (f32::from(prev.origin.x)
                                                    - f32::from(bounds.origin.x))
                                                .abs()
                                                    >= 0.5
                                                    || (f32::from(prev.origin.y)
                                                        - f32::from(bounds.origin.y))
                                                    .abs()
                                                        >= 0.5
                                                    || (f32::from(prev.size.width)
                                                        - f32::from(bounds.size.width))
                                                    .abs()
                                                        >= 0.5
                                                    || (f32::from(prev.size.height)
                                                        - f32::from(bounds.size.height))
                                                    .abs()
                                                        >= 0.5
                                            });
                                        let show_changed =
                                            this.last_synced_show_native != Some(show_native);
                                        if bounds_changed {
                                            this.latest_stage_bounds = Some(bounds);
                                            this.native_sync_dirty = true;
                                        }
                                        if show_changed {
                                            this.native_sync_dirty = true;
                                        }
                                        if this.native_sync_dirty && !this.native_sync_scheduled {
                                            this.native_sync_scheduled = true;
                                            true
                                        } else {
                                            false
                                        }
                                    });
                                    if should_defer {
                                        let weak = entity_for_canvas.downgrade();
                                        window.defer(cx, move |win, app| {
                                            let _ = weak.update(app, |this, wcx| {
                                                this.native_sync_scheduled = false;
                                                this.native_sync_dirty = false;
                                                if let Some(stage_bounds) = this.latest_stage_bounds
                                                {
                                                    let show =
                                                        this.should_display_native_webview();
                                                    this.last_synced_show_native = Some(show);
                                                    this.sync_native_wkwebview(
                                                        win,
                                                        stage_bounds,
                                                        show,
                                                        wcx,
                                                    );
                                                }
                                            });
                                        });
                                    }
                                }
                                #[cfg(not(target_os = "macos"))]
                                let _ = (bounds, window, cx, &entity_for_canvas, show_native);
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                },
            )
            .into_any_element()
    }
}

impl Render for ScenesWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(target_os = "macos"))]
        if self.pending_focus_claim
            && !self.state.native_engine_enabled
            && !self.is_stage_occluded()
            && self.state.active_input == SceneInputField::None
            && self.state.stage_error.is_none()
        {
            if let Some(ref surf) = self.cef_surface {
                let fh = surf.read(cx).focus_handle(cx);
                if !fh.is_focused(window) {
                    fh.focus(window);
                }
                self.pending_focus_claim = false;
            }
        }
        #[cfg(target_os = "macos")]
        let _ = window;

        let visible_arc = self.state.visible_items_arc();
        let visible_count = visible_arc.len();
        let active_idx = if visible_count == 0 {
            0
        } else {
            self.state.active_index.min(visible_count - 1)
        };
        let active_item = visible_arc.get(active_idx).cloned();
        let cinema_mode = self.state.cinema_mode;

        div()
            .id("fabushi-scenes-workspace")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(rgb(0x05060B))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if this.handle_key_event(ev, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                if this.is_stage_occluded()
                    || this.state.interaction_mode == SceneInteractionMode::Explore
                {
                    return;
                }
                let dy = match ev.delta {
                    ScrollDelta::Pixels(pt) => -f32::from(pt.y),
                    ScrollDelta::Lines(pt) => -pt.y * 42.0,
                };
                if this.handle_stage_wheel_swipe(dy, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(self.render_top_progress_hairline(visible_count, active_idx))
            .child(if cinema_mode {
                self.render_cinema_exit_strip(active_item.as_ref(), visible_count, active_idx, cx)
            } else {
                self.render_slim_top_bar(active_item.as_ref(), visible_count, cx)
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .map(|row| {
                        let Some(ref item) = active_item else {
                            return row.child(render_empty_stage(self, cx));
                        };
                        row.child(
                            // Center full-screen stage + bottom-left Douyin caption & tour control bar
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h_full()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .w_full()
                                        .overflow_hidden()
                                        .child(if item.uses_live_webview() {
                                            self.render_live_stage(item, cx)
                                        } else {
                                            render_polymorphic_gpui_stage(self, item, cx)
                                        }),
                                )
                                .when(!cinema_mode, |col| {
                                    col.child(render_douyin_bottom_caption_bar(self, item, cx))
                                }),
                        )
                        .when(!cinema_mode, |r| {
                            r.child(self.render_right_douyin_rail(item, visible_count, cx))
                        })
                    }),
            )
            .when_some(
                active_item
                    .as_ref()
                    .filter(|_| self.state.caption_expanded),
                |root, item| root.child(render_expanded_caption_sheet(self, item, cx)),
            )
            .when_some(
                active_item
                    .as_ref()
                    .filter(|_| self.state.comments_drawer_open),
                |root, item| root.child(render_comments_drawer(self, item, cx)),
            )
            .when(self.state.publish_modal_open, |root| {
                root.child(render_publish_scene_modal(self, &self.palette, cx))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod stage_route_key_tests {
    use super::canonical_stage_route_key;

    #[test]
    fn strips_runtime_query_params_without_reloading_prewarmed_slides() {
        let preloaded = "http://127.0.0.1:41234/s/tok/fapp/io.fabushi.demo/?interaction=explore&autoplay_tour=0&muted=1&preload=1&dpr=auto";
        let active = "http://127.0.0.1:41234/s/tok/fapp/io.fabushi.demo/?interaction=browse&autoplay_tour=1&muted=0&preload=0&dpr=turbo";
        assert_eq!(
            canonical_stage_route_key(preloaded),
            "http://127.0.0.1:41234/s/tok/fapp/io.fabushi.demo/"
        );
        assert_eq!(
            canonical_stage_route_key(preloaded),
            canonical_stage_route_key(active)
        );
        // Preserves structural params such as `video=1` and third-party query params.
        assert_ne!(
            canonical_stage_route_key(
                "http://127.0.0.1:41234/s/tok/scene/wave/?video=0&mode=browse&muted=1"
            ),
            canonical_stage_route_key(
                "http://127.0.0.1:41234/s/tok/scene/wave/?video=1&mode=browse&muted=0"
            )
        );
        assert_eq!(
            canonical_stage_route_key("https://example.com/game?level=3&muted=1"),
            "https://example.com/game?level=3"
        );
        // Empty URL stays empty so explicit `reload_active_stage` always triggers a reload.
        assert_eq!(canonical_stage_route_key(""), "");
    }
}
