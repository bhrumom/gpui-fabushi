//! Unified Douyin-style Immersive Browse Stage & Code Scenes Runtime Host (`ScenesWorkspace`).
//!
//! Powered by a 4-slot directional lookahead Live View Recycler Pool (`[N - dir, N, N + dir, N + 2*dir]`)
//! across both macOS native `EmbeddedWkWebView` (`MacSceneDeck`) and Linux/Windows `CefEngineSurface`:
//! - Instant `<16ms` vertical slide swaps with 40ms warm-promotion staggered cascade prewarming
//! - Zero-GPU-contention outgoing `SCENE_SUSPEND_JS` freeze at millisecond 0 of every swipe
//! - Strict monotonic `slide_gen` + `slug` event filtering (zero stale cross-slide frames ever)
//! - Zero-click keyboard ownership (`claim_first_responder()` on macOS, `CefEngineSurface` direct
//!   game input on Linux/Windows) so Arrow keys / WASD / Space ALWAYS drive the live game cleanly
//! - Unambiguous conflict-free feed switching (`PageUp`/`PageDown`, `[`/`]`, `Cmd/Ctrl + ↑/↓`,
//!   momentum-filtered wheel physics, and right-rail / bottom-dock wheel-swipe zones)
//! - Sleek full-bleed Cinema/Focus mode, adaptive DPR tier switcher + live FPS telemetry,
//!   auto-fading controls keycaps, and instant verified `.fapp` cover-art + shimmer handoff.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use bot_browser::engine::CefEngineHost;
#[cfg(not(target_os = "macos"))]
use bot_browser::engine::{EngineStatus, OpenTabOptions};
use fabushi_harness::fworld::{FWorldError, FWorldManifest, FWorldStore, OwnedFWorld};
use fabushi_harness::scenes::{
    DynamicSceneRegistration, LocalSceneRuntimeServer, SceneBridgeEvent, SceneBridgeEventKind,
    SceneDprMode, SceneInteractionMode, ScenePosterCache, sanitize_scene_slug,
    scene_clear_preload_flag_js, scene_resume_view_js, scene_set_evicting_js,
    scene_set_host_scroll_ownership_js, scene_set_swipe_lock_until_js,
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
use crate::components::bots::macos_wkwebview::{
    MacSceneDeck, NativeSceneScrollEvent, SceneSlotPresentation,
};
#[cfg(target_os = "macos")]
use crate::components::bots::{EmbeddedWkWebView, WkWebViewConfig, WkWebViewEvent};
use crate::components::ui::{pop_last_char, sanitize_paste_text};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::browser::engine_surface::CefEngineSurface;
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::fworld_stage::{FWorldCameraMode, FWorldStageEngine, FWorldStageTelemetry};

#[cfg(not(target_os = "macos"))]
use super::pool::cover_card_accent_colors;
#[cfg(target_os = "macos")]
use super::pool::{
    MACOS_SWIPE_SPRING_DURATION_MS, RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS,
    should_loading_finished_mark_warm_ready,
};
use super::pool::{
    LiveStagePool, MAX_BACKGROUND_PREWARM_DEPTH, MAX_LIVE_POOL_SLOTS, NextSlotPrewarmStatus,
    PREWARM_TIMEOUT_MS, PooledSlotMeta, SCENE_FOCUS_JS, SCENE_SUSPEND_JS, ScenePerfTier, StageSlot,
    SwipeSpringTransition, append_loopback_runtime_params,
    build_scene_resume_and_focus_js_with_tour, build_scene_set_dpr_js, build_scene_set_muted_js,
    effective_prewarm_delay_ms, is_fps_gated_prewarm_eligible,
    should_reload_slot_on_plugin_installed,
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
    MAX_CONCURRENT_CLOUD_PREFETCHES, PublishTargetMode, SceneInputField, ScenesWorkspaceState,
    TourPlaybackState,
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

#[inline]
const fn scene_perf_tier_to_fworld_scale(tier: ScenePerfTier) -> f32 {
    match tier {
        ScenePerfTier::Auto => 0.72,
        ScenePerfTier::Turbo => 0.62,
        ScenePerfTier::Extreme => 0.50,
        ScenePerfTier::Crisp => 1.0,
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
    ConnectExternalSite {
        url: String,
    },
    SyncExternalSite {
        domain: String,
    },
    RemoveExternalSite {
        domain: String,
    },
    EnsureFappPluginInstalled {
        app_id: String,
        version: String,
        download_url: Option<String>,
        local_fapp_path: Option<String>,
        prefetch_only: bool,
    },
    FetchFWorldBundle {
        slug: String,
        expected_sha256: Option<String>,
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

/// Parses a JSON event payload delivered directly over macOS `WKScriptMessageHandler`
/// (`window.webkit.messageHandlers.fabushiScene.postMessage(...)`) into [`SceneBridgeEvent`],
/// matching the exact schema of the loopback HTTP `/events` endpoint with sub-ms XPC latency.
pub fn parse_scene_bridge_event_json(raw: &str) -> Option<SceneBridgeEvent> {
    #[derive(serde::Deserialize)]
    struct WireBridgePayload {
        #[serde(default)]
        slug: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        detail: String,
        #[serde(default, alias = "tour_supported")]
        supported: Option<bool>,
        #[serde(default, alias = "tour_state")]
        state: Option<String>,
        #[serde(default, alias = "tour_elapsed_secs")]
        elapsed_secs: Option<f32>,
        #[serde(default, alias = "tour_duration_secs")]
        duration_secs: Option<f32>,
        #[serde(default)]
        fps: Option<u32>,
        #[serde(default)]
        dpr_scale: Option<f32>,
        #[serde(default)]
        capability: Option<String>,
        #[serde(default)]
        frame_ms: Option<f32>,
        #[serde(default)]
        drs_scale: Option<f32>,
        #[serde(default)]
        governor_active: Option<bool>,
    }

    let payload: WireBridgePayload = serde_json::from_str(raw.trim()).ok()?;
    let kind = match payload.kind.trim().to_ascii_lowercase().as_str() {
        "swipe_next" => SceneBridgeEventKind::SwipeNext,
        "swipe_prev" => SceneBridgeEventKind::SwipePrev,
        "ready" => SceneBridgeEventKind::Ready,
        "first_frame_ready" => SceneBridgeEventKind::FirstFrameReady,
        "mode_changed" => SceneBridgeEventKind::ModeChanged,
        "tour_state_changed" => SceneBridgeEventKind::TourStateChanged,
        "interaction_auto_takeover" => SceneBridgeEventKind::InteractionAutoTakeover,
        "error" => SceneBridgeEventKind::Error,
        _ => return None,
    };
    let clean_state = payload
        .state
        .map(|s| s.chars().take(32).collect::<String>())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (kind == SceneBridgeEventKind::TourStateChanged && !payload.detail.is_empty())
                .then(|| payload.detail.chars().take(32).collect())
        });
    let clean_cap = payload.capability.as_deref().and_then(|c| {
        match c.trim().to_ascii_lowercase().as_str() {
            "interactive_3d" => Some("interactive_3d".to_string()),
            "keyboard_game" => Some("keyboard_game".to_string()),
            "passive_cinema" => Some("passive_cinema".to_string()),
            _ => None,
        }
    });
    Some(SceneBridgeEvent {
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
        frame_ms: payload
            .frame_ms
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 10_000.0),
        drs_scale: payload
            .drs_scale
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 4.0),
        governor_active: payload.governor_active,
    })
}

/// Converts a BGRA8 snapshot buffer into a compact JPEG poster (`<= 960px` wide, quality 80)
/// off the UI thread for `ScenePosterCache` persistence.
pub fn encode_bgra_snapshot_to_poster_jpeg(
    width: u32,
    height: u32,
    mut bgra: Vec<u8>,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bgra.len() != expected {
        return None;
    }
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let rgba = image::RgbaImage::from_raw(width, height, bgra)?;
    let mut dyn_img = image::DynamicImage::ImageRgba8(rgba);
    if width > 960 {
        let target_h = ((u64::from(height) * 960) / u64::from(width)).max(1) as u32;
        dyn_img = dyn_img.resize(960, target_h, image::imageops::FilterType::Triangle);
    }
    let rgb = dyn_img.to_rgb8();
    let mut encoded = Vec::with_capacity(32 * 1024);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 80);
    enc.encode_image(&rgb).ok()?;
    (!encoded.is_empty()).then_some(encoded)
}

#[inline]
fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u64::MAX as u128) as u64)
}

/// Cryptographically verifies a `.fapp` archive (`manifest.json`, `integrity.sha256`, Ed25519
/// signature, and constant-time SHA-256 of both manifest and the single extracted cover entry via
/// [`fabushi_harness::apps::package::extract_verified_fapp_cover_fast`]) without decompressing
/// sibling HTML/JS assets or running full HTML SAST (`SP-F06`).
pub fn extract_verified_fapp_cover_bytes(
    fapp_bytes: &[u8],
    policy: &fabushi_harness::apps::FappVerificationPolicy,
    preferred_cover_rel: Option<&str>,
) -> Option<Vec<u8>> {
    if fapp_bytes.is_empty() || fapp_bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    fabushi_harness::apps::package::extract_verified_fapp_cover_fast(
        fapp_bytes,
        policy,
        preferred_cover_rel,
    )
    .ok()
    .flatten()
}

/// Deferred warm-slot activation payload executed strictly in `on_swipe_settle` after the
/// hardware `CASpringAnimation` finishes (`SP-F08` animation-only swipe window).
#[cfg(target_os = "macos")]
struct PendingSettleResume {
    item_id: String,
    resume_js: String,
    is_muted: bool,
    allow_input: bool,
    host_owns_scroll: bool,
}

/// Read-only snapshot of `ScenesWorkspace` pool, cache, and spring invariants for
/// performance & leak regression verification (`SP-M2` Layer 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScenesPerfAuditSnapshot {
    pub pool_active_slots: usize,
    pub pool_recycled_spares: usize,
    pub pool_total_allocated_handles: usize,
    pub cover_image_cache_len: usize,
    pub fetching_cover_ids_len: usize,
    pub loading_poster_keys_len: usize,
    pub downloading_plugin_ids_len: usize,
    pub plugin_cover_bytes_len: usize,
    pub pending_dynamic_scenes_len: usize,
    pub fworld_loading_slugs_len: usize,
    pub fworld_fetching_slugs_len: usize,
    pub swipe_spring_active: bool,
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
    prewarm_watchdog_gen: u64,
    failed_prewarm_item_ids: HashSet<String>,
    active_ready_at: Option<Instant>,
    active_was_warm_promoted: bool,
    last_telemetry_notify_at: Option<Instant>,
    last_swipe_dir: i8,
    swipe_spring: SwipeSpringTransition,
    outgoing_slide_snapshot: Option<OutgoingSlideSnapshot>,
    pub(super) latest_stage_height_px: f32,
    poster_cache: Arc<ScenePosterCache>,
    cover_image_cache: RefCell<HashMap<String, Option<Arc<RenderImage>>>>,
    fetching_cover_ids: HashSet<String>,
    loading_poster_keys: HashSet<String>,
    #[cfg(target_os = "macos")]
    scene_deck: Option<MacSceneDeck>,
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
    #[cfg(target_os = "macos")]
    outgoing_anim_until: Option<(String, Instant)>,
    #[cfg(target_os = "macos")]
    swipe_anim_until: Option<Instant>,
    #[cfg(target_os = "macos")]
    swipe_settle_gen: u64,
    #[cfg(target_os = "macos")]
    pending_settle_resume: Option<PendingSettleResume>,
    #[cfg(target_os = "macos")]
    rapid_swipe_debounce_gen: u64,
    #[cfg(target_os = "macos")]
    pending_cold_nav_item_id: Option<String>,
    #[cfg(target_os = "macos")]
    cover_fade_until: Option<Instant>,
    #[cfg(target_os = "macos")]
    pending_cover_reveal_after_swipe: bool,
    #[cfg(target_os = "macos")]
    poster_capture_scheduled_keys: HashSet<String>,
    #[cfg(target_os = "macos")]
    pending_poster_capture_item_id: Option<(String, String)>,
    #[cfg(not(target_os = "macos"))]
    cef_host: Option<Arc<CefEngineHost>>,
    cef_surface: Option<Entity<CefEngineSurface>>,
    #[cfg(not(target_os = "macos"))]
    cef_pool: LiveStagePool<u64>,
    fworld_engine_enabled: bool,
    fworld_engine: FWorldStageEngine,
    fworld_loading_slugs: HashSet<String>,
    fworld_fetching_slugs: HashSet<String>,
    fworld_failed_slugs: HashSet<String>,
    fworld_loop_gen: u64,
    fworld_loop_running: bool,
    fworld_last_tick_at: Option<Instant>,
    fworld_stage_size_px: (u32, u32),
    fworld_dragging: bool,
    fworld_last_mouse_pos: Option<Point<Pixels>>,
}

fn default_fworld_engine_enabled() -> bool {
    std::env::var("FABUSHI_ENABLE_FWORLD_ENGINE")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

impl Drop for ScenesWorkspace {
    fn drop(&mut self) {
        self.fworld_loop_gen = self.fworld_loop_gen.wrapping_add(1).max(1);
        self.fworld_loop_running = false;
        self.fworld_engine.clear_active_world();
        #[cfg(target_os = "macos")]
        {
            self.set_wkwebview_freeze_image(None);
            for mut handle in self.wk_pool.drain_all_handles() {
                handle.set_allow_first_responder(false);
                handle.set_media_suspended(true);
                handle.set_scene_presentation(SceneSlotPresentation::Parked);
                handle.destroy();
            }
            if let Some(mut deck) = self.scene_deck.take() {
                deck.destroy();
            }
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
        Self::new_with_fworld_store(palette, language_id, cef_host, FWorldStore::open_default(), cx)
    }

    pub fn new_with_fworld_store(
        palette: TdesktopThemePalette,
        language_id: String,
        cef_host: Option<Arc<CefEngineHost>>,
        fworld_store: FWorldStore,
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
            prewarm_watchdog_gen: 1,
            failed_prewarm_item_ids: HashSet::new(),
            active_ready_at: None,
            active_was_warm_promoted: false,
            last_telemetry_notify_at: None,
            last_swipe_dir: 1,
            swipe_spring: SwipeSpringTransition::new(),
            outgoing_slide_snapshot: None,
            latest_stage_height_px: 640.0,
            poster_cache: ScenePosterCache::open_default_lazy(),
            cover_image_cache: RefCell::new(HashMap::new()),
            fetching_cover_ids: HashSet::new(),
            loading_poster_keys: HashSet::new(),
            #[cfg(target_os = "macos")]
            scene_deck: None,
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
            #[cfg(target_os = "macos")]
            outgoing_anim_until: None,
            #[cfg(target_os = "macos")]
            swipe_anim_until: None,
            #[cfg(target_os = "macos")]
            swipe_settle_gen: 0,
            #[cfg(target_os = "macos")]
            pending_settle_resume: None,
            #[cfg(target_os = "macos")]
            rapid_swipe_debounce_gen: 0,
            #[cfg(target_os = "macos")]
            pending_cold_nav_item_id: None,
            #[cfg(target_os = "macos")]
            cover_fade_until: None,
            #[cfg(target_os = "macos")]
            pending_cover_reveal_after_swipe: false,
            #[cfg(target_os = "macos")]
            poster_capture_scheduled_keys: HashSet::new(),
            #[cfg(target_os = "macos")]
            pending_poster_capture_item_id: None,
            #[cfg(not(target_os = "macos"))]
            cef_host,
            cef_surface: None,
            #[cfg(not(target_os = "macos"))]
            cef_pool: LiveStagePool::new(MAX_LIVE_POOL_SLOTS),
            fworld_engine_enabled: default_fworld_engine_enabled(),
            fworld_engine: FWorldStageEngine::new(fworld_store),
            fworld_loading_slugs: HashSet::new(),
            fworld_fetching_slugs: HashSet::new(),
            fworld_failed_slugs: HashSet::new(),
            fworld_loop_gen: 1,
            fworld_loop_running: false,
            fworld_last_tick_at: None,
            fworld_stage_size_px: (1280, 720),
            fworld_dragging: false,
            fworld_last_mouse_pos: None,
        };
        ws.ensure_runtime_server_started(cx);
        ws
    }

    #[cfg(target_os = "macos")]
    fn is_swipe_anim_active(&mut self) -> bool {
        if let Some(until) = self.swipe_anim_until {
            if Instant::now() < until {
                return true;
            }
            self.swipe_anim_until = None;
        }
        false
    }

    #[cfg(target_os = "macos")]
    fn is_cover_fade_active(&mut self) -> bool {
        if let Some(until) = self.cover_fade_until {
            if Instant::now() < until {
                return true;
            }
            self.cover_fade_until = None;
        }
        false
    }

    #[cfg(target_os = "macos")]
    fn set_wkwebview_freeze_image(&mut self, next: Option<Arc<RenderImage>>) {
        if let Some(prev) = std::mem::replace(&mut self.wkwebview_freeze_image, next) {
            crate::ui::enqueue_evicted_render_image(prev);
        }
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

    /// Cancels any pending directional neighbor prewarm window (called on every swipe, reload,
    /// or panel hide so rapid swiping dedicates 100% GPU/CPU strictly to the active slide).
    fn cancel_pending_prewarm(&mut self) {
        self.prewarm_generation = self.prewarm_generation.wrapping_add(1).max(1);
        self.prewarm_watchdog_gen = self.prewarm_watchdog_gen.wrapping_add(1).max(1);
        self.prewarm_timer_gen = None;
        self.prewarm_ready_for_gen = None;
        self.active_ready_at = None;
        self.active_was_warm_promoted = false;
    }

    /// Immediately suspends an outgoing active slot's `rAF`, WebGL draw calls, and WebAudio at
    /// millisecond 0 of a swipe transition (`SCENE_SUSPEND_JS`) BEFORE the spring animation glides
    /// its last rendered `IOSurface` / `CefEngineSurface` frame off-screen, dedicating 100% of GPU
    /// bandwidth to the incoming slide with zero GPU contention.
    fn freeze_outgoing_slot_immediately(&mut self, outgoing_item_id: &str) {
        #[cfg(target_os = "macos")]
        {
            let _ = self.wk_pool.suspend_outgoing_immediately(outgoing_item_id, |slot| {
                slot.handle.evaluate_js(SCENE_SUSPEND_JS);
            });
            if let Some(slot) = self.wk_pool.get_mut(outgoing_item_id) {
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let host_opt = self.cef_host.clone();
            let _ = self.cef_pool.suspend_outgoing_immediately(outgoing_item_id, |slot| {
                if let Some(ref host) = host_opt {
                    // Suspend rAF/WebGL/WebAudio at millisecond 0; `activate_pooled_tabs` (or
                    // `suspend_all_cef_slots` for non-CEF transitions) switches `user_visible_tab`
                    // and transitions hidden tabs to sleep residency without a redundant pre-switch
                    // `sleep_pooled_tab` lock while this tab is still `user_visible_tab`.
                    Self::eval_js_on_cef_tab(Arc::clone(host), slot.handle, SCENE_SUSPEND_JS);
                }
            });
        }
    }

    #[inline]
    fn can_start_neighbor_prewarm(&self) -> bool {
        if self.prewarm_ready_for_gen != Some(self.prewarm_generation) {
            return false;
        }
        #[cfg(target_os = "macos")]
        if self.swipe_anim_until.is_some_and(|until| Instant::now() < until) {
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

    fn record_failed_prewarm_item(&mut self, item_id: String) {
        if item_id.is_empty() {
            return;
        }
        if self.failed_prewarm_item_ids.len() >= 256
            && !self.failed_prewarm_item_ids.contains(&item_id)
        {
            self.failed_prewarm_item_ids.clear();
        }
        self.failed_prewarm_item_ids.insert(item_id);
    }

    fn clear_failed_prewarm_for_app_or_scene(&mut self, key: &str) {
        if self.failed_prewarm_item_ids.is_empty() {
            return;
        }
        let needle = key.trim();
        if needle.is_empty() {
            return;
        }
        self.failed_prewarm_item_ids.retain(|id| {
            if id.eq_ignore_ascii_case(needle) {
                return false;
            }
            if self.state.ui_plugins.iter().any(|it| {
                it.id == *id
                    && it
                        .ui_plugin_app_id()
                        .is_some_and(|aid| aid.eq_ignore_ascii_case(needle))
            }) {
                return false;
            }
            if self
                .state
                .all_scenes
                .iter()
                .any(|s| s.id == *id && s.slug.eq_ignore_ascii_case(needle))
            {
                return false;
            }
            true
        });
    }

    /// Aborts a stalled or errored background prewarm slot (`Error` bridge event or `6_000 ms`
    /// watchdog timeout), parking it cleanly so `has_background_slot_prewarming` never deadlocks.
    fn abort_background_prewarm_by_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Some(failed_id) = self.wk_pool.mark_prewarm_failed_by_key(key) else {
                return false;
            };
            self.record_failed_prewarm_item(failed_id.clone());
            let stage_bounds = self.latest_stage_bounds;
            let deck_ref = self.scene_deck.as_ref();
            if let Some(slot) = self.wk_pool.get_mut(&failed_id) {
                slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                } else if let Some(bounds) = stage_bounds {
                    slot.handle
                        .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
                } else {
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
            }
            self.mark_native_sync_dirty();
            cx.notify();
            true
        }
        #[cfg(not(target_os = "macos"))]
        {
            let Some(failed_id) = self.cef_pool.mark_prewarm_failed_by_key(key) else {
                return false;
            };
            self.record_failed_prewarm_item(failed_id.clone());
            if let Some(slot) = self.cef_pool.get_mut(&failed_id)
                && let Some(ref host) = self.cef_host
            {
                Self::eval_js_on_cef_tab(Arc::clone(host), slot.handle, SCENE_SUSPEND_JS);
                host.sleep_pooled_tab(slot.handle);
            }
            cx.notify();
            true
        }
    }

    /// Arms a `PREWARM_TIMEOUT_MS` (`6_000 ms`) watchdog timer for a background prewarm slot so a
    /// hung/broken neighbor is automatically released and never deadlocks subsequent slides.
    fn schedule_background_prewarm_watchdog(
        &mut self,
        target_item_id: String,
        cx: &mut Context<Self>,
    ) {
        if is_headless_test_env() {
            return;
        }
        self.prewarm_watchdog_gen = self.prewarm_watchdog_gen.wrapping_add(1).max(1);
        let target_gen = self.prewarm_watchdog_gen;
        let timeout = std::time::Duration::from_millis(PREWARM_TIMEOUT_MS);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor().timer(timeout).await;
            let _ = weak.update(app, |this, cx| {
                if this.prewarm_watchdog_gen != target_gen {
                    return;
                }
                let is_active = this
                    .state
                    .active_item()
                    .is_some_and(|it| it.id == target_item_id);
                if is_active {
                    return;
                }
                #[cfg(target_os = "macos")]
                let still_prewarming = this.wk_pool.is_slot_prewarming(&target_item_id);
                #[cfg(not(target_os = "macos"))]
                let still_prewarming = this.cef_pool.is_slot_prewarming(&target_item_id);
                if still_prewarming {
                    this.abort_background_prewarm_by_key(&target_item_id, cx);
                }
            });
        })
        .detach();
    }

    /// Starts the stabilization timer (`1200 ms`), then launches 1-deep (`N + dir` only) GPU
    /// prewarming strictly when active FPS is healthy (`>= 35 FPS`).
    fn schedule_staggered_prewarm(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env()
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
        let delay_ms = effective_prewarm_delay_ms(self.active_was_warm_promoted);
        let delay = std::time::Duration::from_millis(delay_ms);
        self.prewarm_timer_gen = Some(target_gen);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor().timer(delay).await;
            let _ = weak.update(app, |this, cx| {
                if this.prewarm_generation != target_gen
                    || !this.active_slot_is_warm_ready()
                    || this.is_stage_occluded()
                {
                    return;
                }
                if this.active_ready_at.is_none_or(|t| t.elapsed() < delay) {
                    this.active_ready_at =
                        Instant::now().checked_sub(delay).or_else(|| Some(Instant::now()));
                }
                this.prewarm_ready_for_gen = Some(target_gen);
                this.mark_native_sync_dirty();
                #[cfg(not(target_os = "macos"))]
                this.prewarm_neighbor_cef_if_applicable(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Captures the outgoing slide's live CEF frame or cover before stepping on Linux/Windows.
    #[cfg(not(target_os = "macos"))]
    fn capture_outgoing_slide_snapshot(&self, cx: &App) -> Option<OutgoingSlideSnapshot> {
        if is_headless_test_env() {
            return None;
        }
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return None;
        }
        let item = items.get(self.state.active_index.min(len - 1))?;
        let (accent_rgb, glow_rgba) = cover_card_accent_colors(&item.id, item.is_playable_game());
        let image = self
            .cef_surface
            .as_ref()
            .and_then(|surf| surf.read(cx).rendered_image().cloned())
            .map(ImageSource::Render)
            .or_else(|| self.resolve_item_cover_image(item));
        let icon_emoji = item.icon_emoji().to_string();
        Some(OutgoingSlideSnapshot {
            title: item.title.clone(),
            icon_emoji,
            accent_rgb,
            glow_rgba,
            image,
        })
    }

    /// Starts the display-vsync damped-spring vertical swipe transition on Linux/Windows CEF.
    /// Paced strictly inside `Render::render` via `window.request_animation_frame()` (zero 8ms
    /// background timer threads, settling cleanly to 0-FPS idle once finished or cancelled).
    #[cfg(not(target_os = "macos"))]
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
        let _ = self.swipe_spring.start(dir, self.latest_stage_height_px);
        cx.notify();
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
        if self.palette == palette {
            return;
        }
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

    /// Read-only inspection snapshot of pool, cache, and spring state for Layer 3 perf/leak audits.
    #[doc(hidden)]
    pub fn perf_audit_snapshot(&self) -> ScenesPerfAuditSnapshot {
        #[cfg(target_os = "macos")]
        let (pool_active_slots, pool_recycled_spares, pool_total_allocated_handles) = (
            self.wk_pool.len(),
            self.wk_pool.recycled_count(),
            self.wk_pool.total_allocated_handles(),
        );
        #[cfg(not(target_os = "macos"))]
        let (pool_active_slots, pool_recycled_spares, pool_total_allocated_handles) = (
            self.cef_pool.len(),
            self.cef_pool.recycled_count(),
            self.cef_pool.total_allocated_handles(),
        );
        ScenesPerfAuditSnapshot {
            pool_active_slots,
            pool_recycled_spares,
            pool_total_allocated_handles,
            cover_image_cache_len: self.cover_image_cache.borrow().len(),
            fetching_cover_ids_len: self.fetching_cover_ids.len(),
            loading_poster_keys_len: self.loading_poster_keys.len(),
            downloading_plugin_ids_len: self.state.downloading_plugin_ids.len(),
            plugin_cover_bytes_len: self.state.plugin_cover_bytes.len(),
            pending_dynamic_scenes_len: self.state.pending_dynamic_scenes.len(),
            fworld_loading_slugs_len: self.fworld_loading_slugs.len(),
            fworld_fetching_slugs_len: self.fworld_fetching_slugs.len(),
            swipe_spring_active: self.swipe_spring.is_active(),
        }
    }

    /// Dispatches a production `SceneBridgeEvent` directly through `handle_scene_bridge_event` for
    /// Layer 3 telemetry-deduplication and invalidation audits.
    #[doc(hidden)]
    pub fn dispatch_bridge_event_for_audit(
        &mut self,
        ev: SceneBridgeEvent,
        cx: &mut Context<Self>,
    ) {
        self.handle_scene_bridge_event(ev, cx);
    }

    // -------------------------------------------------------------------------
    // Native `.fworld` v2 Stage Engine Integration & Preloading
    // -------------------------------------------------------------------------

    /// Shared handle to the `.fworld` store (local/bundled + `~/.fabushi/cache/fworlds` + cloud manifest).
    pub fn fworld_store(&self) -> FWorldStore {
        self.fworld_engine.store().clone()
    }

    /// Returns whether experimental native `.fworld` engine takeover is enabled.
    /// Defaults to `false` so all 3D worlds render with 100% authentic Three.js/WebGL2 `.fapp`
    /// shaders, lighting, textures, and post-processing.
    pub fn is_fworld_engine_enabled(&self) -> bool {
        self.fworld_engine_enabled
    }

    /// Explicitly enables or disables native `.fworld` takeover at runtime.
    pub fn set_fworld_engine_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.fworld_engine_enabled == enabled {
            return;
        }
        self.fworld_engine_enabled = enabled;
        if !enabled {
            self.deactivate_fworld_stage();
            self.fworld_loading_slugs.clear();
            self.fworld_fetching_slugs.clear();
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    /// Resolves a verified `.fworld` slug for `item` when native `.fworld` takeover is explicitly
    /// enabled and no prior remote download failed for it.
    pub fn resolve_fworld_slug_for_item(&self, item: &ImmersiveFeedItem) -> Option<String> {
        if !self.fworld_engine_enabled {
            return None;
        }
        if let Some(scene) = item.code_scene()
            && self.state.playback_mode == CodeScenePlaybackMode::Video
            && scene.video_url.is_some()
        {
            return None;
        }
        let slug = item.resolve_fworld_slug(self.fworld_engine.store())?;
        if self.fworld_failed_slugs.contains(&slug) {
            return None;
        }
        Some(slug)
    }

    /// Returns the verified `.fworld` slug for the currently focused slide, if any.
    pub fn active_fworld_slug(&self) -> Option<String> {
        if !self.fworld_engine_enabled {
            return None;
        }
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return None;
        }
        let item = items.get(self.state.active_index.min(len - 1))?;
        self.resolve_fworld_slug_for_item(item)
    }

    /// Returns `true` when the currently focused slide routes directly to `FWorldStageEngine`
    /// (ZERO `WKWebView` / ZERO `CefEngineSurface` / ZERO `.fapp` HTML!).
    pub fn is_fworld_active(&self) -> bool {
        self.active_fworld_slug().is_some()
    }

    /// Returns `true` when the active `.fworld` slide is decoded and mounted in `FWorldStageEngine`.
    pub fn is_fworld_ready(&self) -> bool {
        self.active_fworld_slug().is_some_and(|slug| {
            self.fworld_engine.active_slug() == Some(slug.as_str())
                && self.fworld_engine.is_active()
        })
    }

    /// Live telemetry snapshot from `FWorldStageEngine`.
    pub fn fworld_stats(&self) -> FWorldStageTelemetry {
        self.fworld_engine.stats()
    }

    /// Honest HUD badge text (`⚡ .fworld 原生引擎 · {FPS} FPS` + `· MetalFX` on macOS when active).
    pub fn fworld_hud_badge(&self) -> String {
        self.fworld_engine.format_hud_badge(&self.language_id)
    }

    /// Merges a verified remote `/api/v1/fabushi/worlds/manifest` payload into `FWorldStore`.
    pub fn register_remote_fworld_manifest(
        &mut self,
        manifest: FWorldManifest,
        cx: &mut Context<Self>,
    ) {
        self.fworld_engine
            .store()
            .register_remote_manifest(manifest);
        self.fworld_failed_slugs.clear();
        if self.fworld_engine_enabled {
            self.sync_active_stage(cx);
            cx.notify();
        }
    }

    /// Receives a decoded `Arc<OwnedFWorld>` (from off-thread local read or cloud `/worlds/{slug}`),
    /// activating it immediately if still focused and warming neighbor `[N-1, N, N+1, N+2]` bundles.
    pub fn on_fworld_loaded(
        &mut self,
        slug: &str,
        world: Arc<OwnedFWorld>,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        let clean = slug.trim().to_ascii_lowercase();
        self.fworld_loading_slugs.remove(&clean);
        self.fworld_fetching_slugs.remove(&clean);
        self.fworld_failed_slugs.remove(&clean);
        if !self.fworld_engine_enabled {
            return;
        }
        if self.active_fworld_slug().as_deref() == Some(clean.as_str()) {
            self.activate_loaded_fworld(&clean, world, cx);
        } else if !prefetch_only {
            cx.notify();
        }
        self.schedule_fworld_neighbor_preloads(cx);
    }

    /// Records a `.fworld` download/decode failure; falls back cleanly to `.fapp` WebView when active.
    pub fn on_fworld_load_failed(
        &mut self,
        slug: &str,
        _err: String,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        let clean = slug.trim().to_ascii_lowercase();
        self.fworld_loading_slugs.remove(&clean);
        self.fworld_fetching_slugs.remove(&clean);
        let was_active = self.active_fworld_slug().as_deref() == Some(clean.as_str());
        self.fworld_failed_slugs.insert(clean);
        if was_active || !prefetch_only {
            self.deactivate_fworld_stage();
            self.sync_active_stage(cx);
            cx.notify();
        }
    }

    fn sync_fworld_telemetry_to_state(&mut self) {
        if !self.is_fworld_ready() {
            return;
        }
        let st = self.fworld_engine.stats();
        self.state.scene_ready = true;
        self.state.stage_loading = false;
        self.state.stage_error = None;
        self.state.tour_supported = true;
        self.state.is_paused = st.tour_paused;
        self.state.tour_elapsed_secs = Some(st.tour_elapsed_secs);
        self.state.tour_duration_secs = (st.tour_duration_secs > 0.0).then_some(st.tour_duration_secs);
        if st.fps > 0 {
            self.state.live_fps = Some(st.fps);
        }
        if st.gpu_ms.is_finite() && st.gpu_ms > 0.0 {
            self.state.live_frame_ms = Some(st.gpu_ms);
        }
        match st.camera_mode {
            FWorldCameraMode::AutoTour => {
                self.state.interaction_mode = SceneInteractionMode::Browse;
                self.state.tour_state = if st.tour_paused {
                    TourPlaybackState::Paused
                } else {
                    TourPlaybackState::Playing
                };
            }
            FWorldCameraMode::FreeExplore | FWorldCameraMode::RideNode { .. } => {
                self.state.interaction_mode = SceneInteractionMode::Explore;
                self.state.tour_state = TourPlaybackState::Interactive;
            }
        }
    }

    fn stop_fworld_loop(&mut self) {
        self.fworld_loop_gen = self.fworld_loop_gen.wrapping_add(1).max(1);
        self.fworld_loop_running = false;
        self.fworld_last_tick_at = None;
        self.fworld_dragging = false;
        self.fworld_last_mouse_pos = None;
    }

    fn deactivate_fworld_stage(&mut self) {
        self.stop_fworld_loop();
        self.fworld_engine.clear_active_world();
    }

    /// Arms display-vsync `.fworld` frame pacing (ticked strictly inside `Render::render` via
    /// `window.request_animation_frame()` with zero background software polling timers).
    fn ensure_fworld_loop_running(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env() || self.is_stage_occluded() || !self.is_fworld_ready() {
            self.stop_fworld_loop();
            return;
        }
        if self.fworld_loop_running {
            return;
        }
        self.fworld_loop_gen = self.fworld_loop_gen.wrapping_add(1).max(1);
        self.fworld_loop_running = true;
        self.fworld_last_tick_at = Some(Instant::now());
        cx.notify();
    }

    fn activate_loaded_fworld(
        &mut self,
        slug: &str,
        world: Arc<OwnedFWorld>,
        cx: &mut Context<Self>,
    ) {
        self.fworld_engine
            .set_render_scale(scene_perf_tier_to_fworld_scale(self.state.perf_tier));
        self.fworld_engine.set_active_world(slug, world);
        if !is_headless_test_env() {
            let (w, h) = self.fworld_stage_size_px;
            let _ = self.fworld_engine.tick_and_render(w, h, 0.0);
        }
        self.sync_fworld_telemetry_to_state();
        self.active_ready_at = Some(Instant::now());
        self.pending_focus_claim = true;
        self.mark_native_sync_dirty();
        self.ensure_fworld_loop_running(cx);
        self.schedule_fworld_neighbor_preloads(cx);
        cx.notify();
    }

    /// Preloads neighboring `.fworld` bundles (`[N-1, N, N+1, N+2]`) off-thread into `FWorldStore`
    /// RAM LRU (`0` GPU FBO bytes) for `< 8 ms` slide switches — streaming missing remote worlds
    /// into `~/.fabushi/cache/fworlds/` in the background.
    fn schedule_fworld_neighbor_preloads(&mut self, cx: &mut Context<Self>) {
        if !self.fworld_engine_enabled {
            return;
        }
        let store = self.fworld_engine.store().clone();
        let window_slugs =
            self.state
                .fworld_window_slugs(self.last_swipe_dir, &store, &self.fworld_failed_slugs);
        let mut local_to_decode = Vec::new();
        for slug in window_slugs {
            if store.get_cached(&slug).is_some() {
                continue;
            }
            if store.has_local_fworld(&slug) {
                if !is_headless_test_env() {
                    local_to_decode.push(slug);
                }
            } else if let Some(entry) = store.manifest_entry(&slug)
                && self.fworld_fetching_slugs.insert(slug.clone())
            {
                cx.emit(ScenesWorkspaceEvent::FetchFWorldBundle {
                    slug,
                    expected_sha256: (!entry.sha256.trim().is_empty()).then_some(entry.sha256),
                    prefetch_only: true,
                });
            }
        }
        if !local_to_decode.is_empty() {
            self.fworld_engine.preload_neighbors(&local_to_decode);
        }
    }

    fn activate_or_load_fworld(&mut self, slug: &str, cx: &mut Context<Self>) {
        let clean = slug.trim().to_ascii_lowercase();
        if self.fworld_engine.active_slug() == Some(clean.as_str())
            && self.fworld_engine.is_active()
        {
            self.sync_fworld_telemetry_to_state();
            self.ensure_fworld_loop_running(cx);
            self.schedule_fworld_neighbor_preloads(cx);
            return;
        }
        // Instant `< 8 ms` RAM LRU hit!
        if let Some(cached) = self.fworld_engine.store().get_cached(&clean) {
            self.activate_loaded_fworld(&clean, cached, cx);
            return;
        }

        self.stop_fworld_loop();
        self.fworld_engine.clear_active_world();
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.state.stage_error = None;

        let store = self.fworld_engine.store().clone();
        if store.has_local_fworld(&clean) {
            if self.fworld_loading_slugs.insert(clean.clone()) {
                let slug_bg = clean.clone();
                let manifest_sha = store
                    .manifest_entry(&clean)
                    .map(|e| e.sha256)
                    .filter(|s| !s.trim().is_empty());
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let slug_read = slug_bg.clone();
                    let res = app
                        .background_executor()
                        .spawn(async move { store.load_world(&slug_read) })
                        .await;
                    let _ = weak.update(app, |this, cx| match res {
                        Ok(world) => this.on_fworld_loaded(&slug_bg, world, false, cx),
                        Err(FWorldError::Sha256Mismatch { .. } | FWorldError::NotFound(_))
                            if manifest_sha.is_some() =>
                        {
                            this.fworld_loading_slugs.remove(&slug_bg);
                            if this.fworld_fetching_slugs.insert(slug_bg.clone()) {
                                cx.emit(ScenesWorkspaceEvent::FetchFWorldBundle {
                                    slug: slug_bg,
                                    expected_sha256: manifest_sha,
                                    prefetch_only: false,
                                });
                            }
                        }
                        Err(err) => {
                            this.on_fworld_load_failed(&slug_bg, err.to_string(), false, cx);
                        }
                    });
                })
                .detach();
            }
            self.schedule_fworld_neighbor_preloads(cx);
            return;
        }

        // Fresh DMG / uncached cloud `.fworld`: give the active slide 100% network priority first;
        // once `on_fworld_loaded` fires, `schedule_fworld_neighbor_preloads` immediately streams
        // `[N+1, N+2, N-1]` into `~/.fabushi/cache/fworlds/` in the background.
        if let Some(entry) = store.manifest_entry(&clean) {
            if self.fworld_fetching_slugs.insert(clean.clone()) {
                cx.emit(ScenesWorkspaceEvent::FetchFWorldBundle {
                    slug: clean,
                    expected_sha256: (!entry.sha256.trim().is_empty()).then_some(entry.sha256),
                    prefetch_only: false,
                });
            }
        }
    }

    pub fn toggle_fworld_ride_train(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_fworld_ready() {
            return;
        }
        if self.fworld_engine.toggle_ride_train() {
            self.sync_fworld_telemetry_to_state();
        }
        self.focus_active_stage_surface(window, cx);
    }

    pub fn toggle_fworld_great_turn(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_fworld_ready() {
            return;
        }
        if self.fworld_engine.toggle_great_turn() {
            self.sync_fworld_telemetry_to_state();
        }
        self.focus_active_stage_surface(window, cx);
    }

    // -------------------------------------------------------------------------
    // Keyboard & Focus Ownership (AppShell Integration)
    // -------------------------------------------------------------------------

    /// Returns `true` on macOS when an unoccluded, visually-ready active `WKWebView` inside Swipe
    /// Feed should retain AppKit `NSWindow.firstResponder` so arrow keys, WASD, and Space drive
    /// the game directly. Always returns `false` while a native `.fworld` slide is active.
    pub fn should_native_webview_own_keyboard(&self) -> bool {
        if self.is_fworld_active() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            if self.is_stage_occluded()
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
    /// any occluding overlay or modal text input. Always returns `false` while a native `.fworld`
    /// slide is active so an unmounted CEF surface NEVER steals keyboard focus!
    pub fn is_live_cef_stage_focused(&self, window: &Window, cx: &App) -> bool {
        if self.is_fworld_active() {
            return false;
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.is_stage_occluded()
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
    /// - Active `.fworld` native 3D slide (all platforms): ALWAYS `ScenesWorkspace`'s handle!
    /// - Linux/Windows live WebView game/scene: `CefEngineSurface`'s focus handle (zero-click gameplay!)
    /// - Modals / Drawers / Loading / macOS GPUI fallback: `ScenesWorkspace`'s handle.
    pub fn preferred_focus_handle(&self, cx: &App) -> FocusHandle {
        if self.is_fworld_active() {
            return self.focus_handle.clone();
        }
        #[cfg(not(target_os = "macos"))]
        {
            if !self.is_stage_occluded()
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
        if self.is_fworld_active() {
            if let Some(win) = window {
                self.focus_handle.focus(win);
                self.pending_focus_claim = false;
            }
            cx.notify();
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

    /// Atomically applies a full Moments + UI Plugins + Bot Avatars + Publish Identities snapshot
    /// in a single cache invalidation, single stage sync, and single `cx.notify()`.
    pub fn apply_feed_snapshot(
        &mut self,
        bot_avatars: Vec<ImmersiveAuthorInfo>,
        publish_identities: Vec<ImmersiveAuthorInfo>,
        active_actor_id: Option<String>,
        ui_plugins: Vec<ImmersiveFeedItem>,
        external_items: Vec<ImmersiveFeedItem>,
        cx: &mut Context<Self>,
    ) {
        let had_active = self.state.active_item().is_some();
        self.failed_prewarm_item_ids.clear();
        self.state.apply_feed_batch(
            bot_avatars,
            publish_identities,
            active_actor_id.as_deref(),
            ui_plugins,
            external_items,
        );
        self.refresh_installed_fapp_ids_cache();
        self.sync_feed_sequence_to_runtime();
        if !had_active && self.state.active_item().is_some() {
            self.state.reset_active_item_playback_flags();
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn set_ui_plugins(&mut self, items: Vec<ImmersiveFeedItem>, cx: &mut Context<Self>) {
        let had_active = self.state.active_item().is_some();
        self.failed_prewarm_item_ids.clear();
        self.state.set_ui_plugins(items);
        self.refresh_installed_fapp_ids_cache();
        self.sync_feed_sequence_to_runtime();
        if !had_active && self.state.active_item().is_some() {
            self.state.reset_active_item_playback_flags();
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    pub fn focus_plugin_or_item(&mut self, target_id: &str, cx: &mut Context<Self>) {
        let prev_active_id = self.state.active_item().map(|it| it.id);
        if self.state.focus_by_id_or_app_id(target_id) {
            let new_active_id = self.state.active_item().map(|it| it.id);
            if let Some(ref oid) = prev_active_id
                && new_active_id.as_deref() != Some(oid.as_str())
            {
                self.freeze_outgoing_slot_immediately(oid);
            }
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
        self.mark_native_sync_dirty();
        cx.notify();
    }

    pub fn runtime_server_arc(&self) -> Option<Arc<LocalSceneRuntimeServer>> {
        self.runtime_server.clone()
    }

    pub fn ram_mounted_plugin_sha256(&self, app_id: &str) -> Option<String> {
        self.state
            .ram_mounted_plugin_sha256(app_id)
            .map(ToString::to_string)
    }

    pub fn on_plugin_ram_mounted(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.on_plugin_ram_mounted_with_sha(app_id, None, cx);
    }

    pub fn on_plugin_ram_mounted_with_sha(
        &mut self,
        app_id: &str,
        package_sha256: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .mark_plugin_ram_mounted_with_sha(app_id, package_sha256.as_deref());
        self.clear_failed_prewarm_for_app_or_scene(app_id);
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
            // mark native sync dirty so if the stabilization timer has already elapsed,
            // `N + dir` / `N + 2*dir` starts prewarming cleanly; keep cloud pipeline full!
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
        self.clear_failed_prewarm_for_app_or_scene(app_id);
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

    /// Receives an asynchronously fetched and off-thread-decoded cover thumbnail (local installed
    /// `.fapp`, verified local `.fapp` archive, or remote `/api/v1/fabushi/apps/packages/{app_id}/cover`),
    /// seeding `state.plugin_cover_bytes` AND `ScenePosterCache` for instant cold-jump cover display.
    pub fn on_plugin_cover_loaded(
        &mut self,
        item_id: &str,
        decoded: Option<Arc<RenderImage>>,
        raw_bytes: Option<Arc<Vec<u8>>>,
        cache_result: bool,
        cx: &mut Context<Self>,
    ) {
        self.fetching_cover_ids.remove(item_id);
        if let Some(ref raw) = raw_bytes {
            self.state
                .cache_plugin_cover_bytes(item_id, Arc::clone(raw));
            if let Some(matched) = self
                .state
                .visible_items_arc()
                .iter()
                .find(|it| it.id == item_id)
            {
                if let Some(aid) = matched.ui_plugin_app_id() {
                    self.state.cache_plugin_cover_bytes(aid, Arc::clone(raw));
                }
                let poster_key = matched.poster_cache_key();
                let _ = self.poster_cache.seed_ram_shared_if_absent(&poster_key, raw);
            }
            #[cfg(target_os = "macos")]
            if let Some(ref deck) = self.scene_deck {
                deck.predecode_poster(raw.as_slice());
            }
        }
        #[cfg(not(target_os = "macos"))]
        let decoded = decoded.or_else(|| {
            raw_bytes
                .as_ref()
                .and_then(|raw| decode_image_bytes_to_render_image(raw))
        });
        let has_raw = raw_bytes.is_some();
        let has_img = decoded.is_some();
        if has_img || cache_result {
            self.insert_cover_cache_entry(item_id, decoded);
        }
        if (has_img || has_raw)
            && let Some(active) = self.state.active_item()
            && active.id == item_id
        {
            #[cfg(target_os = "macos")]
            if let Some(ref raw) = raw_bytes
                && !self.is_cover_fade_active()
                && !self.is_stage_occluded()
                && !self.active_slot_is_warm_ready()
            {
                let subtitle = self.loading_subtitle_for_item(&active);
                if let Some(ref deck) = self.scene_deck {
                    deck.set_cover_state(
                        Some(raw.as_slice()),
                        Some(&active.title),
                        Some(&subtitle),
                        true,
                    );
                }
            }
            self.mark_native_sync_dirty();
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
        self.clear_failed_prewarm_for_app_or_scene(app_id);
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
        let prev_active_id = self.state.active_item().map(|it| it.id);
        self.state.set_filter(filter, focus_item_id.as_deref());
        let new_active_id = self.state.active_item().map(|it| it.id);
        if let Some(ref oid) = prev_active_id
            && new_active_id.as_deref() != Some(oid.as_str())
        {
            self.freeze_outgoing_slot_immediately(oid);
        }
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

    #[inline]
    fn active_item_id(&self) -> Option<String> {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return None;
        }
        items
            .get(self.state.active_index.min(len - 1))
            .map(|it| it.id.clone())
    }

    fn active_slot_is_warm_ready(&self) -> bool {
        if self.is_fworld_active() {
            return self.is_fworld_ready();
        }
        if self.state.scene_ready {
            return true;
        }
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return false;
        }
        let Some(item) = items.get(self.state.active_index.min(len - 1)) else {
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
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len <= 1 {
            return NextSlotPrewarmStatus::Idle;
        }
        let cur = self.state.active_index.min(len - 1);
        let sign: isize = if self.last_swipe_dir < 0 { -1 } else { 1 };
        let n = len as isize;
        let next_idx = (((cur as isize + sign) % n) + n) as usize % len;
        let Some(next) = items.get(next_idx) else {
            return NextSlotPrewarmStatus::Idle;
        };
        if let Some(slug) = self.resolve_fworld_slug_for_item(next) {
            return if self.fworld_engine.store().get_cached(&slug).is_some() {
                NextSlotPrewarmStatus::Ready
            } else if self.fworld_loading_slugs.contains(&slug)
                || self.fworld_fetching_slugs.contains(&slug)
            {
                NextSlotPrewarmStatus::Prewarming
            } else {
                NextSlotPrewarmStatus::Idle
            };
        }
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

    pub fn should_display_native_webview(&self) -> bool {
        if self.is_fworld_active() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            !self.is_stage_occluded()
                && self.state.stage_error.is_none()
                && self
                    .state
                    .active_item()
                    .is_some_and(|it| it.uses_live_webview())
        }
        #[cfg(not(target_os = "macos"))]
        {
            !self.is_stage_occluded()
                && self.state.stage_error.is_none()
                && self.active_stage_target().is_some()
        }
    }

    fn suspend_all_cef_slots(&mut self) {
        #[cfg(not(target_os = "macos"))]
        if let Some(host) = self.cef_host.clone() {
            for slot in self.cef_pool.iter_mut() {
                if !slot.meta.preloaded_paused || slot.is_prewarming {
                    Self::eval_js_on_cef_tab(Arc::clone(&host), slot.handle, SCENE_SUSPEND_JS);
                    slot.meta.preloaded_paused = true;
                }
                slot.is_prewarming = false;
                host.sleep_pooled_tab(slot.handle);
            }
            self.cef_pool.for_each_recycled_mut(|_, tid| {
                host.sleep_pooled_tab(*tid);
            });
        }
    }

    fn hide_all_wk_pool_slots(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.outgoing_anim_until = None;
            self.swipe_anim_until = None;
            self.pending_settle_resume = None;
            self.pending_cold_nav_item_id = None;
            self.cover_fade_until = None;
            self.pending_cover_reveal_after_swipe = false;
            self.pending_poster_capture_item_id = None;
            if let (Some(deck), Some(bounds)) = (self.scene_deck.as_ref(), self.latest_stage_bounds)
            {
                deck.sync_frame(bounds, false);
            }
            let deck_ref = self.scene_deck.as_ref();
            for slot in self.wk_pool.iter_mut() {
                slot.is_prewarming = false;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                } else {
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
            }
            let deck_ref = self.scene_deck.as_ref();
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_host_scroll_swipe_enabled(false);
                handle.set_allow_first_responder(false);
                handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(handle, SceneSlotPresentation::Parked);
                } else {
                    handle.set_scene_presentation(SceneSlotPresentation::Parked);
                }
            });
            self.native_sync_dirty = true;
        }
    }

    /// Returns `true` when the active slide is a non-hosted, non-game scene currently in `Browse`
    /// (or `passive_cinema`) mode where the native host owns vertical wheel-to-swipe physics.
    fn should_host_own_scroll_for_active(&self) -> bool {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return false;
        }
        let Some(active) = items.get(self.state.active_index.min(len - 1)) else {
            return false;
        };
        if active.is_hosted_url_plugin() || active.is_playable_game() {
            return false;
        }
        self.state.is_active_passive_cinema()
            || self.state.interaction_mode == SceneInteractionMode::Browse
    }

    /// Synchronizes native host scroll ownership (macOS `GPUIWKWebView::scrollWheel:` /
    /// Linux & Windows `CefEngineSurface::swipe_browse_passthrough`) and JS bridge
    /// `setHostScrollOwnership(bool)` for the currently active slide (`SP-F05`, `SP-F07`).
    fn sync_host_scroll_ownership_for_active(&mut self, cx: &mut Context<Self>) {
        let host_owns = self.should_host_own_scroll_for_active();
        #[cfg(target_os = "macos")]
        {
            let _ = cx;
            if let Some(active) = self.state.active_item()
                && let Some(slot) = self.wk_pool.get(&active.id)
            {
                slot.handle.set_host_scroll_swipe_enabled(host_owns);
                slot.handle
                    .evaluate_js(scene_set_host_scroll_ownership_js(host_owns));
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(ref surf) = self.cef_surface {
                surf.update(cx, |s, _| {
                    s.set_swipe_browse_passthrough(host_owns);
                });
            }
            self.eval_scene_js(scene_set_host_scroll_ownership_js(host_owns));
        }
    }

    /// Returns the `item_id` of the single 1-deep forward neighbor (`N + dir`) whose warm GPU
    /// `IOSurface` should remain resident in `WarmStandby` behind opaque `Active` on macOS.
    #[cfg(target_os = "macos")]
    fn warm_standby_neighbor_item_id(&self) -> Option<String> {
        self.state
            .directional_lookahead_items(self.last_swipe_dir)
            .into_iter()
            .take(MAX_BACKGROUND_PREWARM_DEPTH)
            .next()
            .map(|it| it.id)
    }

    /// Publishes the ordered visible feed sequence to `LocalSceneRuntimeServer` so background
    /// Tokio-driven AOT pre-prepare and bidirectional prewarming stay aligned (`SP-F04`).
    fn sync_feed_sequence_to_runtime(&self) {
        let Some(ref srv) = self.runtime_server else {
            return;
        };
        let visible = self.state.visible_items_arc();
        let app_ids: Vec<String> = visible
            .iter()
            .filter_map(|it| it.ui_plugin_app_id().map(ToString::to_string))
            .collect();
        if !app_ids.is_empty() {
            let refs: Vec<&str> = app_ids.iter().map(String::as_str).collect();
            srv.set_feed_sequence(&refs);
        }
    }

    pub fn set_externally_occluded(
        &mut self,
        occluded: bool,
        popover_passthrough: bool,
        cx: &mut Context<Self>,
    ) {
        if self.externally_occluded == occluded && self.popover_passthrough == popover_passthrough {
            return;
        }
        let was_occluded = self.is_stage_occluded();
        self.externally_occluded = occluded;
        self.popover_passthrough = popover_passthrough;
        let now_occluded = self.is_stage_occluded();
        if now_occluded {
            self.cancel_pending_prewarm();
            self.stop_fworld_loop();
        }
        self.apply_native_occlusion_transition(was_occluded, now_occluded, popover_passthrough);
        if !now_occluded {
            if self.is_fworld_ready() {
                self.ensure_fworld_loop_running(cx);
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
            self.stop_fworld_loop();
        }
        #[cfg(target_os = "macos")]
        {
            self.outgoing_anim_until = None;
            self.swipe_anim_until = None;
            self.pending_settle_resume = None;
            self.cover_fade_until = None;
            self.pending_cover_reveal_after_swipe = false;
            if now_occluded {
                self.pending_poster_capture_item_id = None;
            }
            let active_item = self.state.active_item();
            let active_id = active_item.as_ref().map(|it| it.id.clone());
            let auto_tour = active_item
                .as_ref()
                .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
            let deck_visible = !now_occluded
                && !self.is_fworld_active()
                && self.state.stage_error.is_none()
                && active_item.as_ref().is_some_and(ImmersiveFeedItem::uses_live_webview);
            let show_active = deck_visible
                && self.active_stage_target().is_some()
                && self.active_slot_is_warm_ready();
            let host_owns_scroll = self.should_host_own_scroll_for_active();
            let stage_bounds = self.latest_stage_bounds;
            let is_muted = self.state.is_muted;
            let dpr_param = self.state.perf_tier.as_dpr_param();
            let allow_input = !popover_passthrough && self.state.active_input == SceneInputField::None;

            if let (Some(deck), Some(bounds)) = (self.scene_deck.as_ref(), stage_bounds) {
                deck.sync_frame(bounds, deck_visible);
            }

            let deck_ref = self.scene_deck.as_ref();
            for slot in self.wk_pool.iter_mut() {
                let is_active = active_id.as_deref() == Some(slot.meta.item_id.as_str());
                if now_occluded {
                    if is_active
                        && !was_occluded
                        && slot.meta.warm_ready
                        && !slot.is_prewarming
                        && !slot.handle.is_hidden()
                    {
                        let _ = slot.handle.request_bgra_snapshot();
                    }
                    slot.is_prewarming = false;
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_popover_passthrough(popover_passthrough);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if let Some(deck) = deck_ref {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                    } else {
                        slot.handle
                            .set_scene_presentation(SceneSlotPresentation::Parked);
                    }
                } else if is_active && show_active {
                    slot.handle.set_popover_passthrough(popover_passthrough);
                    slot.handle.set_host_scroll_swipe_enabled(host_owns_scroll);
                    if let Some(deck) = deck_ref {
                        slot.is_prewarming = false;
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Active);
                        deck.set_cover_state(None, None, None, false);
                        slot.handle.set_media_suspended(is_muted);
                        slot.handle.set_allow_first_responder(allow_input);
                        if allow_input {
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        }
                        if was_occluded {
                            let resume_js = build_scene_resume_and_focus_js_with_tour(
                                is_muted, dpr_param, auto_tour,
                            );
                            slot.handle.evaluate_js(&resume_js);
                            slot.handle
                                .evaluate_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
                        }
                    } else if let Some(bounds) = stage_bounds {
                        slot.is_prewarming = false;
                        slot.handle
                            .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                        slot.handle.set_media_suspended(is_muted);
                        slot.handle.set_allow_first_responder(allow_input);
                        if allow_input {
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        }
                        if was_occluded {
                            let resume_js = build_scene_resume_and_focus_js_with_tour(
                                is_muted, dpr_param, auto_tour,
                            );
                            slot.handle.evaluate_js(&resume_js);
                            slot.handle
                                .evaluate_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
                        }
                    } else {
                        self.pending_focus_claim = true;
                    }
                } else {
                    slot.is_prewarming = false;
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_popover_passthrough(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if let Some(deck) = deck_ref {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                    } else {
                        slot.handle
                            .set_scene_presentation(SceneSlotPresentation::Parked);
                    }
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
        let active_id = self.active_item_id();
        #[cfg(target_os = "macos")]
        {
            let animating_out_id = self
                .outgoing_anim_until
                .as_ref()
                .filter(|(_, until)| Instant::now() < *until)
                .map(|(id, _)| id.clone());
            let warm_standby_id = self.warm_standby_neighbor_item_id();
            let deck_ref = self.scene_deck.as_ref();
            for slot in self.wk_pool.iter_mut() {
                if active_id.as_deref() != Some(slot.meta.item_id.as_str()) {
                    if !slot.meta.preloaded_paused {
                        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                        slot.meta.preloaded_paused = true;
                    }
                    slot.is_prewarming = false;
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if animating_out_id.as_deref() != Some(slot.meta.item_id.as_str()) {
                        let role = if slot.meta.warm_ready
                            && warm_standby_id.as_deref() == Some(slot.meta.item_id.as_str())
                        {
                            SceneSlotPresentation::WarmStandby
                        } else {
                            SceneSlotPresentation::Parked
                        };
                        if let Some(deck) = deck_ref {
                            deck.set_slot_presentation(&slot.handle, role);
                        } else {
                            slot.handle.set_scene_presentation(role);
                        }
                    }
                }
            }
            let deck_ref = self.scene_deck.as_ref();
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_host_scroll_swipe_enabled(false);
                handle.set_allow_first_responder(false);
                handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(handle, SceneSlotPresentation::Parked);
                } else {
                    handle.set_scene_presentation(SceneSlotPresentation::Parked);
                }
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(host) = self.cef_host.clone() {
                for slot in self.cef_pool.iter_mut() {
                    if active_id.as_deref() != Some(slot.meta.item_id.as_str())
                        && (!slot.meta.preloaded_paused || slot.is_prewarming)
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
        self.stop_fworld_loop();
        self.swipe_spring.cancel();
        self.outgoing_slide_snapshot = None;
        self.suspend_active_scene_media();
        #[cfg(target_os = "macos")]
        {
            self.outgoing_anim_until = None;
            self.swipe_anim_until = None;
            self.pending_settle_resume = None;
            self.pending_cold_nav_item_id = None;
            self.cover_fade_until = None;
            self.pending_cover_reveal_after_swipe = false;
            self.pending_poster_capture_item_id = None;
            if let (Some(deck), Some(bounds)) = (self.scene_deck.as_ref(), self.latest_stage_bounds)
            {
                deck.sync_frame(bounds, false);
            }
            let deck_ref = self.scene_deck.as_ref();
            for slot in self.wk_pool.iter_mut() {
                slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                slot.meta.preloaded_paused = true;
                slot.is_prewarming = false;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                } else {
                    slot.handle
                        .set_scene_presentation(SceneSlotPresentation::Parked);
                }
            }
            let deck_ref = self.scene_deck.as_ref();
            self.wk_pool.for_each_recycled_mut(|_, handle| {
                handle.set_host_scroll_swipe_enabled(false);
                handle.set_allow_first_responder(false);
                handle.set_media_suspended(true);
                if let Some(deck) = deck_ref {
                    deck.set_slot_presentation(handle, SceneSlotPresentation::Parked);
                } else {
                    handle.set_scene_presentation(SceneSlotPresentation::Parked);
                }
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
                self.cef_pool.for_each_recycled_mut(|_, tid| {
                    host.sleep_pooled_tab(*tid);
                });
            }
        }
        cx.notify();
    }

    pub fn on_panel_shown(&mut self, cx: &mut Context<Self>) {
        self.externally_occluded = false;
        self.pending_focus_claim = true;
        self.ensure_runtime_server_started(cx);
        self.mark_native_sync_dirty();
        if self.is_fworld_active() {
            self.hide_all_wk_pool_slots();
            self.suspend_all_cef_slots();
            self.sync_active_stage(cx);
            cx.notify();
            return;
        }
        let active_item = self.state.active_item();
        let auto_tour = active_item
            .as_ref()
            .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
        let resume_js = build_scene_resume_and_focus_js_with_tour(
            self.state.is_muted,
            self.state.perf_tier.as_dpr_param(),
            auto_tour,
        );
        let host_owns_scroll = self.should_host_own_scroll_for_active();
        #[cfg(target_os = "macos")]
        if let Some(ref active) = active_item {
            let occluded = self.is_stage_occluded();
            let is_muted = self.state.is_muted;
            let allow_input =
                !self.popover_passthrough && self.state.active_input == SceneInputField::None;
            if let (false, Some(bounds)) = (occluded, self.latest_stage_bounds) {
                if let Some(ref deck) = self.scene_deck {
                    deck.sync_frame(bounds, self.state.stage_error.is_none());
                }
                let deck_ref = self.scene_deck.as_ref();
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    if slot.meta.warm_ready {
                        slot.meta.preloaded_paused = false;
                        slot.is_prewarming = false;
                        slot.handle.set_host_scroll_swipe_enabled(host_owns_scroll);
                        if let Some(deck) = deck_ref {
                            deck.set_slot_presentation(
                                &slot.handle,
                                SceneSlotPresentation::Active,
                            );
                            deck.set_cover_state(None, None, None, false);
                        } else {
                            slot.handle
                                .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                        }
                        slot.handle.set_media_suspended(is_muted);
                        slot.handle.set_allow_first_responder(allow_input);
                        if allow_input {
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        }
                        slot.handle.evaluate_js(&resume_js);
                        slot.handle
                            .evaluate_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.eval_scene_js(&resume_js);
            self.eval_scene_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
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
            let started = if is_headless_test_env() {
                handle.spawn(LocalSceneRuntimeServer::start()).await
            } else {
                handle.spawn(LocalSceneRuntimeServer::start_persistent()).await
            };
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
                    // Flush all bundles that arrived while the server was starting (zero drops!).
                    for (scene_id, entry) in this.state.drain_pending_dynamic_bundles() {
                        server_arc.register_dynamic_scene(entry);
                        this.state.hydrated_bundle_ids.insert(scene_id);
                    }
                    this.runtime_server = Some(Arc::clone(&server_arc));
                    this.sync_feed_sequence_to_runtime();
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
    /// - Background pre-warmed slides (`N + dir`) mark their pool slot `warm_ready = true`
    ///   ONLY on True Visual Ready (`FirstFrameReady`) and transition to `WarmStandby` (macOS
    ///   resident IOSurface behind active, `rAF` frozen at 0% GPU) without mutating active HUD.
    /// - Background `Error` events abort & release the failing prewarm slot cleanly (`SP-F09`).
    /// - Steady-state `TourStateChanged` telemetry suppresses redundant `cx.notify()` redraws.
    fn handle_scene_bridge_event(&mut self, ev: SceneBridgeEvent, cx: &mut Context<Self>) {
        let ev_slug = sanitize_scene_slug(&ev.slug);
        let active_item = self.state.active_item();
        let active_slug = active_item.as_ref().map(ImmersiveFeedItem::stage_slug);
        let active_app_id = active_item
            .as_ref()
            .and_then(|it| it.ui_plugin_app_id().map(sanitize_scene_slug));
        let matches_active = ev.slug.trim().is_empty()
            || active_slug.as_deref() == Some(ev_slug.as_str())
            || active_app_id.as_deref() == Some(ev_slug.as_str());

        // Background pre-warm slot completion & error recovery:
        if !matches_active {
            if ev.kind == SceneBridgeEventKind::FirstFrameReady {
                let mut marked_any = false;
                #[cfg(target_os = "macos")]
                if let Some(marked_id) = self.wk_pool.mark_warm_ready_by_key(&ev_slug) {
                    self.failed_prewarm_item_ids.remove(&marked_id);
                    let warm_standby_id = self.warm_standby_neighbor_item_id();
                    let role = if warm_standby_id.as_deref() == Some(marked_id.as_str()) {
                        SceneSlotPresentation::WarmStandby
                    } else {
                        SceneSlotPresentation::Parked
                    };
                    let stage_bounds = self.latest_stage_bounds;
                    let deck_ref = self.scene_deck.as_ref();
                    if let Some(slot) = self.wk_pool.get_mut(&marked_id) {
                        slot.meta.preloaded_paused = true;
                        slot.is_prewarming = false;
                        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                        slot.handle.set_host_scroll_swipe_enabled(false);
                        slot.handle.set_allow_first_responder(false);
                        slot.handle.set_media_suspended(true);
                        if let Some(deck) = deck_ref {
                            deck.set_slot_presentation(&slot.handle, role);
                        } else if let Some(bounds) = stage_bounds {
                            slot.handle.sync_scene_bounds(bounds, role);
                        } else {
                            slot.handle.set_scene_presentation(role);
                        }
                    }
                    marked_any = true;
                }
                #[cfg(not(target_os = "macos"))]
                if let Some(marked_id) = self.cef_pool.mark_warm_ready_by_key(&ev_slug) {
                    self.failed_prewarm_item_ids.remove(&marked_id);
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
                    // Strictly 1-deep (`MAX_BACKGROUND_PREWARM_DEPTH = 1`): do NOT cascade to `N + 2*dir`!
                    cx.notify();
                }
            } else if ev.kind == SceneBridgeEventKind::Error {
                let _ = self.abort_background_prewarm_by_key(&ev_slug, cx);
            }
            return;
        }

        let before_fp = self.state.telemetry_display_fingerprint();
        let prev_capability = self.state.active_capability.clone();

        // Only record measured FPS / Governor metrics once the scene is actually visually ready
        // (never report a fake 60 FPS while a loading bar is running).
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
                // Step 1: Ensure every non-active slot is strictly suspended (keeping N+dir in WarmStandby).
                self.suspend_non_active_slots();

                let auto_tour = active_item
                    .as_ref()
                    .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
                let resume_js = build_scene_resume_and_focus_js_with_tour(
                    self.state.is_muted,
                    self.state.perf_tier.as_dpr_param(),
                    auto_tour,
                );
                let host_owns_scroll = self.should_host_own_scroll_for_active();
                let scroll_own_js = scene_set_host_scroll_ownership_js(host_owns_scroll);
                if let Some(ref item) = active_item {
                    self.failed_prewarm_item_ids.remove(&item.id);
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
                self.last_telemetry_notify_at = Some(Instant::now());
                self.pending_focus_claim = true;

                #[cfg(target_os = "macos")]
                {
                    let occluded = self.is_stage_occluded();
                    let swipe_active = self.is_swipe_anim_active();
                    let is_muted = self.state.is_muted;
                    let popover = self.popover_passthrough;
                    let allow_input =
                        !occluded && !popover && self.state.active_input == SceneInputField::None;
                    let stage_bounds = self.latest_stage_bounds;
                    let mut did_reveal_crossfade = false;
                    let deck_ref = self.scene_deck.as_ref();
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                            if !occluded {
                                slot.handle.set_host_scroll_swipe_enabled(host_owns_scroll);
                                if let Some(deck) = deck_ref {
                                    slot.handle.set_popover_passthrough(popover);
                                    if swipe_active {
                                        // Hold crossfade until the hardware swipe spring settles so
                                        // incoming does not z-fight the sliding-out outgoing slot.
                                        self.pending_cover_reveal_after_swipe = true;
                                    } else {
                                        deck.set_slot_presentation(
                                            &slot.handle,
                                            SceneSlotPresentation::Active,
                                        );
                                        deck.reveal_active_crossfade(90);
                                        did_reveal_crossfade = true;
                                    }
                                    slot.handle.set_media_suspended(is_muted);
                                    slot.handle.set_allow_first_responder(allow_input);
                                    if allow_input {
                                        slot.handle.claim_first_responder();
                                        self.pending_focus_claim = false;
                                    }
                                    slot.handle.evaluate_js(&resume_js);
                                    slot.handle.evaluate_js(scroll_own_js);
                                } else if let Some(bounds) = stage_bounds {
                                    slot.handle.set_popover_passthrough(popover);
                                    slot.handle
                                        .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                                    slot.handle.set_media_suspended(is_muted);
                                    slot.handle.set_allow_first_responder(allow_input);
                                    if allow_input {
                                        slot.handle.claim_first_responder();
                                        self.pending_focus_claim = false;
                                    }
                                    slot.handle.evaluate_js(&resume_js);
                                    slot.handle.evaluate_js(scroll_own_js);
                                } else {
                                    slot.meta.preloaded_paused = true;
                                }
                            } else {
                                slot.meta.preloaded_paused = true;
                                slot.handle.set_host_scroll_swipe_enabled(false);
                                slot.handle.set_allow_first_responder(false);
                                slot.handle.set_media_suspended(true);
                                if let Some(deck) = deck_ref {
                                    deck.set_slot_presentation(
                                        &slot.handle,
                                        SceneSlotPresentation::Parked,
                                    );
                                } else {
                                    slot.handle
                                        .set_scene_presentation(SceneSlotPresentation::Parked);
                                }
                            }
                        }
                    }
                    if did_reveal_crossfade {
                        self.cover_fade_until =
                            Some(Instant::now() + std::time::Duration::from_millis(110));
                    }
                    self.native_sync_dirty = true;
                    if let Some(ref item) = active_item {
                        self.schedule_first_frame_poster_capture(item, cx);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    if let Some(ref surf) = self.cef_surface {
                        surf.update(cx, |s, _| {
                            s.set_swipe_browse_passthrough(host_owns_scroll);
                        });
                    }
                    self.eval_scene_js(&resume_js);
                    self.eval_scene_js(scroll_own_js);
                }

                // Begin 1200ms FPS-gated 1-deep directional neighbor prewarm (`N + last_swipe_dir`).
                self.schedule_staggered_prewarm(cx);
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                if !self.state.is_active_passive_cinema() {
                    self.state.interaction_mode = SceneInteractionMode::parse_str(&ev.detail);
                }
                self.sync_host_scroll_ownership_for_active(cx);
                #[cfg(target_os = "macos")]
                if !self.is_stage_occluded()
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
                let structural_changed = prev_capability != self.state.active_capability
                    || before_fp.tour_supported != after_fp.tour_supported
                    || before_fp.tour_state != after_fp.tour_state
                    || before_fp.interaction_mode != after_fp.interaction_mode
                    || before_fp.is_paused != after_fp.is_paused
                    || before_fp.governor_active != after_fp.governor_active
                    || before_fp.drs_scale_5pct != after_fp.drs_scale_5pct;
                if structural_changed {
                    self.last_telemetry_notify_at = Some(Instant::now());
                    cx.notify();
                } else if !self.state.cinema_mode && before_fp.fps_bucket != after_fp.fps_bucket {
                    let throttled_ok = self.last_telemetry_notify_at.is_none_or(|t| {
                        t.elapsed() >= std::time::Duration::from_millis(4000)
                    });
                    if throttled_ok {
                        self.last_telemetry_notify_at = Some(Instant::now());
                        cx.notify();
                    }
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
                self.sync_host_scroll_ownership_for_active(cx);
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
        self.clear_failed_prewarm_for_app_or_scene(scene_id);
        self.clear_failed_prewarm_for_app_or_scene(&slug);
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
        if self.installed_fapp_ids_cache.is_empty() {
            return false;
        }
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

    fn has_ready_stage_target_for_item(&self, item: &ImmersiveFeedItem) -> bool {
        use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;
        match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                distribution_kind,
                launch_url,
                installed,
                ..
            } => {
                if *distribution_kind == AppDistributionKind::HostedUrl {
                    return launch_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|raw| {
                            browser_policy::is_public_http_url(raw)
                                && browser_policy::destination_origin(raw).is_some()
                        });
                }
                self.runtime_server.is_some()
                    && (*installed || self.is_fapp_ready_for_loopback(app_id))
            }
            ImmersiveItemPayload::CodeScene(scene) => self
                .runtime_server
                .as_ref()
                .is_some_and(|srv| srv.has_dynamic_scene(&scene.slug)),
            ImmersiveItemPayload::Game {
                app_id, launch_url, ..
            } => {
                if let Some(aid) = app_id.as_deref().filter(|s| !s.trim().is_empty())
                    && self.is_fapp_ready_for_loopback(aid)
                    && self.runtime_server.is_some()
                {
                    return true;
                }
                launch_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|raw| {
                        browser_policy::is_public_http_url(raw)
                            && browser_policy::destination_origin(raw).is_some()
                    })
            }
            _ => false,
        }
    }

    fn active_stage_target(&self) -> Option<ActiveStageTarget> {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return None;
        }
        let item = items.get(self.state.active_index.min(len - 1))?;
        self.resolve_stage_target_for_item(item, false)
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
        if cache.len() >= 96 && !cache.contains_key(item_id) {
            if let Some(evict_key) = cache.keys().next().cloned()
                && let Some(Some(img_arc)) = cache.remove(&evict_key)
            {
                crate::ui::enqueue_evicted_render_image(img_arc);
            }
        }
        cache.insert(item_id.to_string(), decoded);
    }

    /// Instant in-memory raw poster JPEG/PNG lookup for `MacSceneDeck`'s hardware `coverLayer`
    /// and cold-jump cover handoff across all platforms:
    /// checks unified `state.plugin_cover_bytes` first, then `ScenePosterCache::get_ram`
    /// (ZERO duplicate raw cover caches, ZERO synchronous disk I/O!).
    pub fn resolve_item_poster_bytes(&self, item: &ImmersiveFeedItem) -> Option<Arc<Vec<u8>>> {
        if !self.state.plugin_cover_bytes.is_empty()
            && let Some(raw) = self.state.lookup_plugin_cover_bytes(item)
        {
            return Some(raw);
        }
        let poster_key = item.poster_cache_key();
        self.poster_cache.get_ram(&poster_key)
    }

    /// Resolves instant RAM-cached verified `.fapp` cover or `ScenePosterCache` bytes for the
    /// currently focused slide (`0 ms`, zero UI-thread disk I/O).
    pub fn resolve_active_poster_bytes(&self) -> Option<Arc<Vec<u8>>> {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return None;
        }
        let active = items.get(self.state.active_index.min(len - 1))?;
        self.resolve_item_poster_bytes(active)
    }

    #[cfg(target_os = "macos")]
    fn loading_subtitle_for_item(&self, item: &ImmersiveFeedItem) -> String {
        let lang = &self.language_id;
        if let Some(hint) = item
            .ui_plugin_app_id()
            .and_then(|aid| self.state.plugin_download_status.get(aid))
            .filter(|s| !s.trim().is_empty())
        {
            return hint.clone();
        }
        if item.is_playable_game() {
            tr_str(
                lang,
                "正在预热 3D 渲染管线与键盘直通...",
                "Warming WebGL pipeline & direct game controls...",
            )
            .to_string()
        } else {
            tr_str(
                lang,
                "正在启动实时交互场景...",
                "Starting live interactive scene...",
            )
            .to_string()
        }
    }

    /// Pure in-memory cover lookup for `render_live_stage` — ZERO synchronous disk I/O or SHA-256
    /// on the GPUI UI thread.
    fn resolve_item_cover_image(&self, item: &ImmersiveFeedItem) -> Option<ImageSource> {
        if let Some(cached) = self.cover_image_cache.borrow().get(&item.id) {
            return cached.clone().map(ImageSource::Render);
        }
        if let Some(raw_bytes) = self.resolve_item_poster_bytes(item) {
            let decoded = decode_image_bytes_to_render_image(&raw_bytes);
            self.insert_cover_cache_entry(&item.id, decoded.clone());
            if let Some(img_arc) = decoded {
                return Some(ImageSource::Render(img_arc));
            }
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

    /// Warms a single item's persistent `ScenePosterCache` entry from disk into RAM off-thread
    /// and pre-decodes its `CGImageRef` in `MacSceneDeck` ahead of swipe (`SP-F08`).
    fn schedule_single_poster_disk_prefetch(
        &mut self,
        item: &ImmersiveFeedItem,
        cx: &mut Context<Self>,
    ) {
        if is_headless_test_env() {
            return;
        }
        let poster_key = item.poster_cache_key();
        if self.poster_cache.has_ram(&poster_key)
            || !self.loading_poster_keys.insert(poster_key.clone())
        {
            return;
        }
        let cache = Arc::clone(&self.poster_cache);
        let item_id = item.id.clone();
        let app_id_opt = item.ui_plugin_app_id().map(ToString::to_string);
        let key_bg = poster_key.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let loaded = app
                .background_executor()
                .spawn(async move {
                    let raw = cache.load_or_read_disk(&key_bg)?;
                    #[cfg(not(target_os = "macos"))]
                    let decoded = decode_image_bytes_to_render_image(&raw);
                    #[cfg(target_os = "macos")]
                    let decoded: Option<Arc<RenderImage>> = None;
                    Some((raw, decoded))
                })
                .await;
            let _ = weak.update(app, |this, cx| {
                this.loading_poster_keys.remove(&poster_key);
                if let Some((raw, decoded)) = loaded {
                    this.state
                        .cache_plugin_cover_bytes(&item_id, Arc::clone(&raw));
                    if let Some(ref aid) = app_id_opt {
                        this.state.cache_plugin_cover_bytes(aid, Arc::clone(&raw));
                    }
                    #[cfg(target_os = "macos")]
                    {
                        if let Some(ref deck) = this.scene_deck {
                            deck.predecode_poster(raw.as_slice());
                        }
                        let fade_active = this.is_cover_fade_active();
                        if !fade_active
                            && !this.is_stage_occluded()
                            && !this.active_slot_is_warm_ready()
                            && let Some(active) = this.state.active_item()
                            && active.id == item_id
                        {
                            let subtitle = this.loading_subtitle_for_item(&active);
                            if let Some(ref deck) = this.scene_deck {
                                deck.set_cover_state(
                                    Some(raw.as_slice()),
                                    Some(&active.title),
                                    Some(&subtitle),
                                    true,
                                );
                            }
                        }
                    }
                    if let Some(img_arc) = decoded {
                        this.insert_cover_cache_entry(&item_id, Some(img_arc));
                        if this.state.active_item().is_some_and(|it| it.id == item_id) {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Warms persistent `ScenePosterCache` entries from disk into RAM off-thread for
    /// `[N, N + dir, N + 2*dir, N - dir]` so posters are in RAM BEFORE the user swipes.
    fn schedule_poster_disk_prefetches(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env() {
            return;
        }
        for item in self.state.poster_prefetch_targets(self.last_swipe_dir) {
            self.schedule_single_poster_disk_prefetch(&item, cx);
        }
    }

    /// Schedules ONE automatic off-thread first-frame JPEG poster capture (deferred to `2_000 ms`
    /// after `FirstFrameReady` and skipped during background prewarm so GPU readbacks never
    /// collide with initial shader compilation or neighbor prewarm, `SP-F09`).
    #[cfg(target_os = "macos")]
    fn schedule_first_frame_poster_capture(
        &mut self,
        item: &ImmersiveFeedItem,
        cx: &mut Context<Self>,
    ) {
        if is_headless_test_env() || item.cover_asset().is_some() {
            return;
        }
        let poster_key = item.poster_cache_key();
        if self.poster_cache.has_ram(&poster_key)
            || !self.poster_capture_scheduled_keys.insert(poster_key.clone())
        {
            return;
        }
        let item_id = item.id.clone();
        let expected_gen = self.state.active_slide_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(std::time::Duration::from_millis(2_000))
                .await;
            let _ = weak.update(app, |this, _| {
                if this.state.active_slide_gen != expected_gen
                    || this.is_stage_occluded()
                    || this.poster_cache.has_ram(&poster_key)
                    || this.wk_pool.has_background_slot_prewarming(Some(&item_id))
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
                let triggered = this.wk_pool.get(&item_id).is_some_and(|slot| {
                    slot.meta.warm_ready
                        && !slot.is_prewarming
                        && !slot.handle.is_hidden()
                        && slot.handle.request_bgra_snapshot()
                });
                if triggered {
                    this.pending_poster_capture_item_id =
                        Some((item_id.clone(), poster_key.clone()));
                }
            });
        })
        .detach();
    }

    /// Immediately triggers non-blocking cover/poster resolution for `item` (used on cold jumps
    /// 50 slides ahead and lookahead prefetching):
    /// 1. Warms `ScenePosterCache` from disk off-thread.
    /// 2. Extracts verified cover bytes off-thread from installed `~/.fabushi/apps/` OR verified
    ///    local `.fapp` archive (`local_fapp_path` / `assets/market_plugins/{slug}.fapp`), or
    ///    requests cloud `/api/v1/fabushi/apps/packages/{app_id}/cover`.
    fn trigger_nonblocking_cover_extraction(
        &mut self,
        item: &ImmersiveFeedItem,
        cx: &mut Context<Self>,
    ) {
        self.schedule_single_poster_disk_prefetch(item, cx);
        if self.fetching_cover_ids.contains(&item.id)
            || self.cover_image_cache.borrow().contains_key(&item.id)
        {
            return;
        }
        let app_id_ref = match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                distribution_kind:
                    gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind::FappBundle,
                ..
            } => Some(app_id.as_str()),
            ImmersiveItemPayload::Game {
                app_id: Some(aid), ..
            } => Some(aid.as_str()),
            _ => None,
        };
        let Some(app_id) = app_id_ref.filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let cover_rel_ref = item.cover_asset();
        if let Some(rel) = cover_rel_ref {
            let bytes = rel.trim().as_bytes();
            if bytes
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
                || bytes
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
                || bytes
                    .get(..11)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"data:image/"))
                || bytes
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"))
            {
                return;
            }
        }
        let local_fapp_ref = item.local_fapp_path();
        let is_installed = self.is_fapp_installed_locally(app_id);
        if !is_installed && local_fapp_ref.is_none() && cover_rel_ref.is_none() {
            return;
        }
        if self.resolve_item_poster_bytes(item).is_some() {
            return;
        }

        let cover_rel_opt = cover_rel_ref.map(ToString::to_string);
        let local_fapp_opt = local_fapp_ref.map(ToString::to_string);
        self.fetching_cover_ids.insert(item.id.clone());
        let item_id_bg = item.id.clone();
        let app_id_bg = app_id.to_string();

        if (is_installed || local_fapp_opt.is_some())
            && let Some(ref host) = self.fapp_host
        {
            let installer = host.installer_arc();
            let policy = host.verification_policy();
            let cover_rel_bg = cover_rel_opt.clone();
            let local_path_bg = local_fapp_opt.clone();
            let try_cloud_on_miss = cover_rel_opt.is_some();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let app_id_for_installer = app_id_bg.clone();
                let loaded = app
                    .background_executor()
                    .spawn(async move {
                        let mut candidate_rels: Vec<String> = Vec::with_capacity(8);
                        if let Some(ref rel) = cover_rel_bg {
                            let clean = rel.trim().trim_start_matches('/');
                            if !clean.is_empty() {
                                candidate_rels.push(clean.to_string());
                                if !clean.starts_with("ui/web/") {
                                    candidate_rels.push(format!("ui/web/{clean}"));
                                }
                            }
                        }
                        for fb in [
                            "assets/cover.png",
                            "assets/cover.jpg",
                            "assets/cover.jpeg",
                            "assets/cover.webp",
                            "ui/web/assets/cover.png",
                            "ui/web/assets/cover.jpg",
                        ] {
                            if !candidate_rels.iter().any(|c| c == fb) {
                                candidate_rels.push(fb.to_string());
                            }
                        }

                        let mut raw_found: Option<Vec<u8>> = None;
                        if is_installed {
                            for cand in &candidate_rels {
                                if let Ok(asset) = installer
                                    .resolve_verified_asset_arc(&app_id_for_installer, cand)
                                    && !asset.bytes.is_empty()
                                {
                                    raw_found = Some(asset.bytes.to_vec());
                                    break;
                                }
                            }
                        }
                        if raw_found.is_none()
                            && let Some(ref fapp_path) = local_path_bg
                            && let Ok(fapp_bytes) = std::fs::read(fapp_path)
                        {
                            raw_found = extract_verified_fapp_cover_bytes(
                                &fapp_bytes,
                                &policy,
                                cover_rel_bg.as_deref(),
                            );
                        }

                        let raw_vec = raw_found?;
                        let raw_arc = Arc::new(raw_vec);
                        #[cfg(not(target_os = "macos"))]
                        let decoded = decode_image_bytes_to_render_image(&raw_arc);
                        #[cfg(target_os = "macos")]
                        let decoded: Option<Arc<RenderImage>> = None;
                        Some((decoded, raw_arc))
                    })
                    .await;
                let _ = weak.update(app, |this, cx| match loaded {
                    Some((decoded, raw_arc)) => {
                        this.on_plugin_cover_loaded(&item_id_bg, decoded, Some(raw_arc), true, cx);
                    }
                    None if try_cloud_on_miss => {
                        cx.emit(ScenesWorkspaceEvent::FetchPluginCover {
                            item_id: item_id_bg,
                            app_id: app_id_bg,
                        });
                    }
                    None => {
                        this.on_plugin_cover_loaded(&item_id_bg, None, None, true, cx);
                    }
                });
            })
            .detach();
            return;
        }

        if local_fapp_opt.is_some() {
            let policy = fabushi_harness::apps::FappVerificationPolicy::default();
            let cover_rel_bg = cover_rel_opt.clone();
            let local_path_bg = local_fapp_opt;
            let try_cloud_on_miss = cover_rel_opt.is_some();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let loaded = app
                    .background_executor()
                    .spawn(async move {
                        let fapp_path = local_path_bg?;
                        let fapp_bytes = std::fs::read(&fapp_path).ok()?;
                        let raw_vec = extract_verified_fapp_cover_bytes(
                            &fapp_bytes,
                            &policy,
                            cover_rel_bg.as_deref(),
                        )?;
                        let raw_arc = Arc::new(raw_vec);
                        #[cfg(not(target_os = "macos"))]
                        let decoded = decode_image_bytes_to_render_image(&raw_arc);
                        #[cfg(target_os = "macos")]
                        let decoded: Option<Arc<RenderImage>> = None;
                        Some((decoded, raw_arc))
                    })
                    .await;
                let _ = weak.update(app, |this, cx| match loaded {
                    Some((decoded, raw_arc)) => {
                        this.on_plugin_cover_loaded(&item_id_bg, decoded, Some(raw_arc), true, cx);
                    }
                    None if try_cloud_on_miss => {
                        cx.emit(ScenesWorkspaceEvent::FetchPluginCover {
                            item_id: item_id_bg,
                            app_id: app_id_bg,
                        });
                    }
                    None => {
                        this.on_plugin_cover_loaded(&item_id_bg, None, None, true, cx);
                    }
                });
            })
            .detach();
            return;
        }

        cx.emit(ScenesWorkspaceEvent::FetchPluginCover {
            item_id: item_id_bg,
            app_id: app_id_bg,
        });
    }

    /// Asynchronously loads & decodes verified cover thumbnails across the 4-slot directional
    /// window (`[N, N + dir, N + 2*dir, N - dir]`) off the UI thread.
    fn schedule_cover_prefetches(&mut self, cx: &mut Context<Self>) {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return;
        }
        let cur = self.state.active_index.min(len - 1);
        let sign: isize = if self.last_swipe_dir < 0 { -1 } else { 1 };
        let n = len as isize;
        let mut seen = [usize::MAX; MAX_LIVE_POOL_SLOTS];
        let mut seen_len = 0usize;
        for off in [0isize, sign, sign * 2, -sign] {
            if seen_len >= MAX_LIVE_POOL_SLOTS {
                break;
            }
            let idx = (((cur as isize + off) % n) + n) as usize % len;
            if seen[..seen_len].contains(&idx) {
                continue;
            }
            seen[seen_len] = idx;
            seen_len += 1;
            if let Some(item) = items.get(idx) {
                self.trigger_nonblocking_cover_extraction(item, cx);
            }
        }
    }

    /// Maintains up to `MAX_CONCURRENT_CLOUD_PREFETCHES` (3) concurrent background cloud `.fapp`
    /// zero-disk RAM streams in strict lookahead priority order (`N+1` highest, `N+2`, `N+3`, `N-1`).
    /// Active-first bandwidth gating (`SP-F06`): pauses background ZIP downloads while the active
    /// slide `N` is still downloading or not yet ready for loopback serving.
    fn schedule_background_cloud_prefetches(&mut self, cx: &mut Context<Self>) {
        let Some(ref srv) = self.runtime_server else {
            return;
        };
        // Keep `ram_mounted_plugin_ids` and `ram_mounted_plugin_sha256` synchronized with the
        // bounded RAM LRU store so evicted slides re-stream cleanly when approached again.
        self.state
            .ram_mounted_plugin_ids
            .retain(|id| srv.has_ram_mounted_app(id));
        self.state
            .ram_mounted_plugin_sha256
            .retain(|id, _| srv.has_ram_mounted_app(id));

        let items = self.state.visible_items_arc();
        let active_item = (!items.is_empty())
            .then(|| items.get(self.state.active_index.min(items.len() - 1)))
            .flatten();
        let active_app_id = active_item.and_then(ImmersiveFeedItem::ui_plugin_app_id);

        // Active-first bandwidth priority: never compete with an active slide download/unpack.
        if !self.is_fworld_active()
            && let Some(active) = active_item
            && !active.is_hosted_url_plugin()
            && let Some(aid) = active_app_id
            && (self.state.downloading_plugin_ids.contains(aid)
                || !self.is_fapp_ready_for_loopback(aid))
        {
            return;
        }

        let bg_in_flight = self
            .state
            .downloading_plugin_ids
            .iter()
            .filter(|id| active_app_id.is_none_or(|a| !a.eq_ignore_ascii_case(id)))
            .count();
        let budget = MAX_CONCURRENT_CLOUD_PREFETCHES.saturating_sub(bg_in_flight);
        if budget == 0 {
            return;
        }
        let prefetch_candidates = if self.fworld_engine_enabled {
            let store = self.fworld_engine.store().clone();
            self.state
                .next_prefetch_plugins_skipping_fworld(budget, &store, &self.fworld_failed_slugs)
        } else {
            self.state.next_prefetch_plugins(budget)
        };
        for (next_app_id, next_ver, next_dl, _) in prefetch_candidates {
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

    /// Prefetches the next directional `CodeScene` (`N + dir`) HTML bundle ahead of swipe (`SP-F11`).
    fn prefetch_next_code_scene(&mut self, cx: &mut Context<Self>) {
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len <= 1 {
            return;
        }
        let cur = self.state.active_index.min(len - 1);
        let sign: isize = if self.last_swipe_dir < 0 { -1 } else { 1 };
        let n = len as isize;
        let next_idx = (((cur as isize + sign) % n) + n) as usize % len;
        let Some(next_item) = items.get(next_idx) else {
            return;
        };
        let ImmersiveItemPayload::CodeScene(ref scene) = next_item.payload else {
            return;
        };
        let already_registered = self
            .runtime_server
            .as_ref()
            .is_some_and(|srv| srv.has_dynamic_scene(&scene.slug))
            || self
                .state
                .pending_dynamic_scenes
                .contains_key(&scene.slug.trim().to_ascii_lowercase());
        if !already_registered && self.state.fetching_bundle_ids.insert(scene.id.clone()) {
            cx.emit(ScenesWorkspaceEvent::FetchSceneBundle {
                scene_id: scene.id.clone(),
                slug: scene.slug.clone(),
                title: scene.title.clone(),
                video_url: scene.video_url.clone(),
                cover_image_url: scene.cover_image_url.clone(),
            });
        }
    }

    fn request_active_item_hydration(&mut self, cx: &mut Context<Self>) {
        use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;

        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return;
        }
        let Some(item) = items.get(self.state.active_index.min(len - 1)) else {
            return;
        };
        match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                version,
                distribution_kind,
                launch_url,
                download_url,
                installed,
                ..
            } => {
                if *distribution_kind == AppDistributionKind::HostedUrl {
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
                } else if !*installed
                    && !self.is_fapp_ready_for_loopback(app_id)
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
                            app_id: app_id.clone(),
                            version: version.clone(),
                            download_url: download_url.clone(),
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
                        scene_id: scene.id.clone(),
                        slug: scene.slug.clone(),
                        title: scene.title.clone(),
                        video_url: scene.video_url.clone(),
                        cover_image_url: scene.cover_image_url.clone(),
                    });
                }
            }
            ImmersiveItemPayload::Game {
                app_id: Some(aid),
                launch_url: None,
                ..
            } => {
                if !self.is_fapp_ready_for_loopback(aid)
                    && self.runtime_server.is_some()
                    && self.state.downloading_plugin_ids.insert(aid.clone())
                {
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                    cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                        app_id: aid.clone(),
                        version: "1.0.0".to_string(),
                        download_url: None,
                        local_fapp_path: None,
                        prefetch_only: false,
                    });
                }
            }
            _ => {}
        }

        // Prefetch lightweight covers, warm persistent `ScenePosterCache` posters from disk into
        // RAM off-thread, prefetch next CodeScene HTML bundle, and maintain cloud RAM streams.
        self.schedule_cover_prefetches(cx);
        self.schedule_poster_disk_prefetches(cx);
        self.prefetch_next_code_scene(cx);
        self.schedule_background_cloud_prefetches(cx);
    }

    /// Pins the 4-slot `[N, N + dir, N + 2*dir, N - dir]` `.fapp` app IDs on
    /// `LocalSceneRuntimeServer`'s 64 MiB RAM store and triggers Tokio-backed bidirectional AOT
    /// pre-prepare so neighbor slides are already HTML-prepared before swipe (`SP-F04`).
    fn sync_ram_pinned_window(&self) {
        let Some(ref srv) = self.runtime_server else {
            return;
        };
        let items = self.state.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return;
        }
        let cur = self.state.active_index.min(len - 1);
        let sign: isize = if self.last_swipe_dir < 0 { -1 } else { 1 };
        let n = len as isize;
        let mut pinned_refs: Vec<&str> = Vec::with_capacity(MAX_LIVE_POOL_SLOTS);
        for off in [0isize, sign, sign * 2, -sign] {
            if pinned_refs.len() >= MAX_LIVE_POOL_SLOTS {
                break;
            }
            let idx = (((cur as isize + off) % n) + n) as usize % len;
            if let Some(aid) = items.get(idx).and_then(ImmersiveFeedItem::ui_plugin_app_id)
                && !pinned_refs
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(aid))
            {
                pinned_refs.push(aid);
            }
        }
        srv.set_ram_pinned_apps(&pinned_refs);
        if let Some(active_app_id) = items.get(cur).and_then(ImmersiveFeedItem::ui_plugin_app_id) {
            let _ = srv.prewarm_bidirectional_window(active_app_id, self.last_swipe_dir);
        }
    }

    /// Unified slide transition handler:
    /// - Immediately freezes outgoing slot `rAF`/WebGL/audio at millisecond 0 (`SCENE_SUSPEND_JS`)
    ///   BEFORE gliding the outgoing layer out so 100% of GPU bandwidth goes to the incoming slide.
    /// - macOS: drives a locked-120Hz ProMotion hardware `CASpringAnimation` in `MacSceneDeck`
    ///   directly on WindowServer GPU with a strict animation-only window (`SP-F08`).
    /// - Linux/Windows: drives the display-vsync GPUI damped-spring transition around `CefEngineSurface`.
    fn transition_to_current_slide_with_spring(
        &mut self,
        prev_active_id: Option<String>,
        outgoing: Option<OutgoingSlideSnapshot>,
        dir: i8,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let _ = outgoing;
            self.swipe_spring.cancel();
            self.outgoing_slide_snapshot = None;
            self.transition_to_current_slide_macos(prev_active_id, dir, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let new_active_id = self.active_item_id();
            if let Some(ref oid) = prev_active_id
                && new_active_id.as_deref() != Some(oid.as_str())
            {
                self.freeze_outgoing_slot_immediately(oid);
            }
            self.begin_swipe_spring_transition(dir, outgoing, cx);
            self.transition_to_current_slide(cx);
        }
    }

    /// Processes a wheel-to-swipe gesture over the live stage (`Browse` mode / passive cinema).
    pub(super) fn handle_stage_wheel_swipe(&mut self, delta_y: f32, cx: &mut Context<Self>) -> bool {
        let prev_active_id = self.state.active_item().map(|it| it.id);
        #[cfg(not(target_os = "macos"))]
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        #[cfg(target_os = "macos")]
        let outgoing: Option<OutgoingSlideSnapshot> = None;
        if self.state.handle_wheel_step(delta_y) {
            let dir = self.state.last_transition_dir;
            self.last_swipe_dir = if dir < 0 { -1 } else { 1 };
            self.transition_to_current_slide_with_spring(prev_active_id, outgoing, dir, cx);
            return true;
        }
        false
    }

    /// Executes deferred warm-slot JS resume, media unmute, scroll ownership, swipe lock, and
    /// focus claim strictly after the macOS `CASpringAnimation` finishes settling (`SP-F08`).
    #[cfg(target_os = "macos")]
    fn on_swipe_settle(&mut self, target_settle_gen: u64, cx: &mut Context<Self>) {
        if self.swipe_settle_gen != target_settle_gen {
            return;
        }
        self.swipe_anim_until = None;
        self.outgoing_anim_until = None;
        if let Some(pending) = self.pending_settle_resume.take()
            && !self.is_stage_occluded()
            && self
                .state
                .active_item()
                .is_some_and(|it| it.id == pending.item_id)
        {
            let swipe_lock_js = scene_set_swipe_lock_until_js(now_epoch_ms().saturating_add(450));
            let scroll_own_js = scene_set_host_scroll_ownership_js(pending.host_owns_scroll);
            if let Some(slot) = self.wk_pool.get_mut(&pending.item_id) {
                slot.meta.preloaded_paused = false;
                slot.handle
                    .set_host_scroll_swipe_enabled(pending.host_owns_scroll);
                slot.handle.set_media_suspended(pending.is_muted);
                slot.handle.set_allow_first_responder(pending.allow_input);
                if pending.allow_input {
                    slot.handle.claim_first_responder();
                    self.pending_focus_claim = false;
                }
                slot.handle.evaluate_js(&pending.resume_js);
                slot.handle.evaluate_js(scroll_own_js);
                slot.handle.evaluate_js(&swipe_lock_js);
            }
            self.schedule_staggered_prewarm(cx);
        }
        self.native_sync_dirty = true;
        cx.notify();
    }

    /// macOS zero-flicker hardware `MacSceneDeck` slide transition (delegates with zero velocity).
    #[cfg(target_os = "macos")]
    fn transition_to_current_slide_macos(
        &mut self,
        prev_active_id: Option<String>,
        dir: i8,
        cx: &mut Context<Self>,
    ) {
        self.transition_to_current_slide_macos_with_gesture(prev_active_id, dir, 0.0, 0.0, cx);
    }

    /// macOS zero-flicker hardware `MacSceneDeck` slide transition seeded with native gesture
    /// velocity and starting drag offset (`SP-F07`, `SP-F08`, `SP-F09`).
    #[cfg(target_os = "macos")]
    fn transition_to_current_slide_macos_with_gesture(
        &mut self,
        prev_active_id: Option<String>,
        dir: i8,
        initial_velocity_pt_per_s: f64,
        start_drag_offset_y: f64,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_prewarm();
        self.sync_ram_pinned_window();
        self.pending_focus_claim = true;
        self.pending_poster_capture_item_id = None;
        self.pending_settle_resume = None;
        self.pending_cold_nav_item_id = None;
        self.cover_fade_until = None;
        self.pending_cover_reveal_after_swipe = false;
        self.set_wkwebview_freeze_image(None);
        self.native_sync_dirty = true;

        let active_item = self.state.active_item();
        let active_id = active_item.as_ref().map(|it| it.id.clone());
        let outgoing_id = prev_active_id
            .filter(|oid| active_id.as_deref() != Some(oid.as_str()));

        // Millisecond 0: freeze outgoing slot's WebGL rAF & WebAudio BEFORE `animate_swipe`
        // glides its last rendered Metal IOSurface out so 100% GPU bandwidth goes to incoming!
        if let Some(ref oid) = outgoing_id {
            self.freeze_outgoing_slot_immediately(oid);
        }

        // Native `.fworld` slide: hide/park MacSceneDeck + all WKWebView slots immediately and
        // activate directly in `FWorldStageEngine` (`< 8 ms` from RAM LRU, ZERO WebView!).
        if self.is_fworld_active() {
            self.hide_all_wk_pool_slots();
            self.loaded_stage_url.clear();
            self.sync_active_stage(cx);
            cx.notify();
            return;
        }

        let occluded = self.is_stage_occluded();
        let incoming_is_warm = active_id
            .as_deref()
            .is_some_and(|aid| self.wk_pool.is_warm_ready(aid));
        self.active_was_warm_promoted = incoming_is_warm;

        let incoming_poster = if incoming_is_warm {
            None
        } else if let Some(ref active) = active_item {
            let cached = self.resolve_item_poster_bytes(active);
            if cached.is_none() {
                self.trigger_nonblocking_cover_extraction(active, cx);
            }
            cached
        } else {
            None
        };

        let mut animated_outgoing_id: Option<String> = None;
        let mut started_swipe_anim = false;
        let mut settling_ms: u32 = MACOS_SWIPE_SPRING_DURATION_MS;
        if dir != 0 && !occluded && !is_headless_test_env() {
            if let Some(ref active) = active_item {
                let fallback_subtitle = if incoming_is_warm {
                    None
                } else {
                    Some(self.loading_subtitle_for_item(active))
                };
                if let Some(ref deck) = self.scene_deck {
                    let outgoing_wv = outgoing_id
                        .as_deref()
                        .and_then(|oid| self.wk_pool.get(oid))
                        .filter(|s| s.meta.warm_ready)
                        .map(|s| &s.handle);
                    let incoming_wv = if incoming_is_warm {
                        self.wk_pool.get(&active.id).map(|s| &s.handle)
                    } else {
                        None
                    };
                    if outgoing_wv.is_some() {
                        animated_outgoing_id = outgoing_id.clone();
                    }
                    let measured_ms = deck.animate_swipe_with_velocity(
                        outgoing_wv,
                        incoming_wv,
                        dir,
                        incoming_poster.as_deref().map(Vec::as_slice),
                        (!incoming_is_warm).then_some(active.title.as_str()),
                        fallback_subtitle.as_deref(),
                        MACOS_SWIPE_SPRING_DURATION_MS,
                        initial_velocity_pt_per_s,
                        start_drag_offset_y,
                    );
                    if measured_ms > 0 {
                        settling_ms = measured_ms;
                    }
                    started_swipe_anim = true;
                }
            }
        }

        if started_swipe_anim {
            let guard_ms = u64::from(settling_ms.max(MACOS_SWIPE_SPRING_DURATION_MS)) + 15;
            let timer_ms = guard_ms + 5;
            let until = Instant::now() + std::time::Duration::from_millis(guard_ms);
            self.swipe_anim_until = Some(until);
            self.outgoing_anim_until = animated_outgoing_id.as_ref().map(|id| (id.clone(), until));
            self.swipe_settle_gen = self.swipe_settle_gen.wrapping_add(1).max(1);
            let target_settle_gen = self.swipe_settle_gen;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(timer_ms))
                    .await;
                let _ = weak.update(app, |this, cx| {
                    this.on_swipe_settle(target_settle_gen, cx);
                });
            })
            .detach();
        } else {
            self.swipe_anim_until = None;
            self.outgoing_anim_until = None;
        }

        // Suspend all non-active slots cleanly (preserving warm N+dir in `WarmStandby` and
        // keeping any actively sliding-out slot unparked until the spring settles).
        let warm_standby_id = self.warm_standby_neighbor_item_id();
        let deck_ref = self.scene_deck.as_ref();
        for slot in self.wk_pool.iter_mut() {
            if active_id.as_deref() != Some(slot.meta.item_id.as_str()) {
                if !slot.meta.preloaded_paused {
                    slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                    slot.meta.preloaded_paused = true;
                }
                slot.is_prewarming = false;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if animated_outgoing_id.as_deref() != Some(slot.meta.item_id.as_str()) {
                    let role = if slot.meta.warm_ready
                        && warm_standby_id.as_deref() == Some(slot.meta.item_id.as_str())
                    {
                        SceneSlotPresentation::WarmStandby
                    } else {
                        SceneSlotPresentation::Parked
                    };
                    if let Some(d) = deck_ref {
                        d.set_slot_presentation(&slot.handle, role);
                    } else {
                        slot.handle.set_scene_presentation(role);
                    }
                }
            }
        }
        let deck_ref = self.scene_deck.as_ref();
        self.wk_pool.for_each_recycled_mut(|_, handle| {
            handle.set_host_scroll_swipe_enabled(false);
            handle.set_allow_first_responder(false);
            handle.set_media_suspended(true);
            if let Some(d) = deck_ref {
                d.set_slot_presentation(handle, SceneSlotPresentation::Parked);
            } else {
                handle.set_scene_presentation(SceneSlotPresentation::Parked);
            }
        });

        if let Some(active) = active_item {
            let host_owns_scroll = self.should_host_own_scroll_for_active();
            if incoming_is_warm {
                let resume_js = build_scene_resume_and_focus_js_with_tour(
                    self.state.is_muted,
                    self.state.perf_tier.as_dpr_param(),
                    active.should_autoplay_tour(),
                );
                let is_muted = self.state.is_muted;
                let popover = self.popover_passthrough;
                let allow_input =
                    !occluded && !popover && self.state.active_input == SceneInputField::None;
                let stage_bounds = self.latest_stage_bounds;
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    self.loaded_stage_url = slot.meta.url.clone();
                    slot.is_prewarming = false;
                    self.state.scene_ready = true;
                    self.state.stage_loading = false;
                    self.state.stage_error = None;
                    self.active_ready_at = Some(Instant::now());
                    if !occluded {
                        slot.handle.set_popover_passthrough(popover);
                        // Immediately arm native AppKit scroll ownership (1-ns AtomicBool store,
                        // zero JS/ObjC/GPU work) so decaying momentum tail from the outgoing slide
                        // is absorbed and rapid second flicks work during the spring settle window.
                        slot.handle.set_host_scroll_swipe_enabled(host_owns_scroll);
                        if started_swipe_anim {
                            // Animation-only window (`SP-F08`): defer resumeView() / media unmute /
                            // focus claim until `on_swipe_settle` so the spring glides at 120Hz with
                            // zero JS or WebGL shader stalls mid-animation.
                            self.pending_settle_resume = Some(PendingSettleResume {
                                item_id: active.id.clone(),
                                resume_js,
                                is_muted,
                                allow_input,
                                host_owns_scroll,
                            });
                        } else {
                            slot.meta.preloaded_paused = false;
                            if let Some(ref deck) = self.scene_deck {
                                deck.set_slot_presentation(
                                    &slot.handle,
                                    SceneSlotPresentation::Active,
                                );
                                deck.set_cover_state(None, None, None, false);
                            } else if let Some(bounds) = stage_bounds {
                                slot.handle
                                    .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                            }
                            slot.handle.set_media_suspended(is_muted);
                            slot.handle.set_allow_first_responder(allow_input);
                            if allow_input {
                                slot.handle.claim_first_responder();
                                self.pending_focus_claim = false;
                            }
                            slot.handle.evaluate_js(&resume_js);
                            slot.handle
                                .evaluate_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
                            let lock_js =
                                scene_set_swipe_lock_until_js(now_epoch_ms().saturating_add(450));
                            slot.handle.evaluate_js(&lock_js);
                        }
                    } else {
                        slot.meta.preloaded_paused = true;
                        slot.handle.set_host_scroll_swipe_enabled(false);
                        slot.handle.set_allow_first_responder(false);
                        slot.handle.set_media_suspended(true);
                        if let Some(ref deck) = self.scene_deck {
                            deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                        } else {
                            slot.handle
                                .set_scene_presentation(SceneSlotPresentation::Parked);
                        }
                    }
                }
                self.wk_pool.touch(&active.id);
                self.request_active_item_hydration(cx);
                if !started_swipe_anim {
                    self.schedule_staggered_prewarm(cx);
                }
                cx.notify();
                return;
            }

            // Mid-prewarm promotion (`SP-F05`): if the incoming slot is already prewarming toward
            // Frame 1, clear `?preload=1` immediately so it never self-suspends upon Frame 1!
            let already_bound = if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                if slot.meta.preloaded_paused {
                    slot.meta.preloaded_paused = false;
                    slot.handle.evaluate_js(scene_clear_preload_flag_js());
                    let resume_now =
                        scene_resume_view_js(self.state.is_muted, active.should_autoplay_tour());
                    slot.handle.evaluate_js(&resume_now);
                }
                true
            } else {
                false
            };

            // Rapid-swipe cold-nav debounce (`SP-F08`): glide the poster immediately and wait
            // `RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS` (140ms) before booting a brand-new cold WebView
            // so fast TikTok-style swiping skips intermediate cold boots completely!
            if !already_bound && dir != 0 && !occluded && !is_headless_test_env() {
                let target_id = active.id.clone();
                self.pending_cold_nav_item_id = Some(target_id.clone());
                self.rapid_swipe_debounce_gen =
                    self.rapid_swipe_debounce_gen.wrapping_add(1).max(1);
                let target_gen = self.rapid_swipe_debounce_gen;
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    app.background_executor()
                        .timer(std::time::Duration::from_millis(
                            RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS,
                        ))
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        if this.rapid_swipe_debounce_gen != target_gen {
                            return;
                        }
                        if this.pending_cold_nav_item_id.as_deref() == Some(target_id.as_str()) {
                            this.pending_cold_nav_item_id = None;
                            this.native_sync_dirty = true;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }

        self.loaded_stage_url.clear();
        self.sync_active_stage(cx);
        cx.notify();
    }

    /// Unified slide transition handler (used for non-directional focus jumps and Linux/Windows).
    pub(super) fn transition_to_current_slide(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            self.transition_to_current_slide_macos(None, 0, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.cancel_pending_prewarm();
            self.suspend_non_active_slots();
            self.pending_focus_claim = true;
            if self.is_fworld_active() {
                self.suspend_all_cef_slots();
                self.loaded_stage_url.clear();
                self.sync_active_stage(cx);
                cx.notify();
                return;
            }
            let items = self.state.visible_items_arc();
            let active_opt = (!items.is_empty())
                .then(|| items.get(self.state.active_index.min(items.len() - 1)))
                .flatten();
            if let Some(active) = active_opt {
                if let Some(slot) = self.cef_pool.get_mut(&active.id) {
                    let is_warm = slot.meta.warm_ready;
                    let active_tid = slot.handle;
                    self.loaded_stage_url = slot.meta.url.clone();
                    if is_warm {
                        let resume_js = build_scene_resume_and_focus_js_with_tour(
                            self.state.is_muted,
                            self.state.perf_tier.as_dpr_param(),
                            active.should_autoplay_tour(),
                        );
                        self.active_was_warm_promoted = true;
                        slot.meta.preloaded_paused = false;
                        slot.is_prewarming = false;
                        self.state.scene_ready = true;
                        self.state.stage_loading = false;
                        self.state.stage_error = None;
                        self.active_ready_at = Some(Instant::now());
                        self.cef_pool.touch(&active.id);
                        self.sync_ram_pinned_window();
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
    }

    pub fn sync_active_stage(&mut self, cx: &mut Context<Self>) {
        self.sync_ram_pinned_window();
        let items = self.state.visible_items_arc();
        let Some(item) = (!items.is_empty())
            .then(|| items.get(self.state.active_index.min(items.len() - 1)))
            .flatten()
        else {
            self.deactivate_fworld_stage();
            self.hide_all_wk_pool_slots();
            return;
        };

        // Route every world with a real compiled `.fworld` directly to `FWorldStageEngine`
        // (ZERO `WKWebView` / ZERO `CefEngineSurface` / ZERO `.fapp` HTML!).
        if let Some(fworld_slug) = self.resolve_fworld_slug_for_item(item) {
            self.hide_all_wk_pool_slots();
            self.suspend_all_cef_slots();
            self.loaded_stage_url.clear();
            self.activate_or_load_fworld(&fworld_slug, cx);
            self.schedule_cover_prefetches(cx);
            self.schedule_poster_disk_prefetches(cx);
            self.schedule_background_cloud_prefetches(cx);
            return;
        }

        // Non-`.fworld` slide: pause/release active `.fworld` viewport while keeping RAM LRU warm.
        self.deactivate_fworld_stage();
        self.schedule_fworld_neighbor_preloads(cx);

        if !item.uses_live_webview() {
            self.state.stage_loading = false;
            self.hide_all_wk_pool_slots();
            return;
        };

        self.request_active_item_hydration(cx);
        let Some(target) = self.resolve_stage_target_for_item(item, false) else {
            // Package is streaming/unpacking or runtime server is starting — keep WebViews
            // parked while hardware `coverLayer` (macOS) or GPUI cover card renders cleanly.
            #[cfg(target_os = "macos")]
            {
                self.native_sync_dirty = true;
            }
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
            self.set_wkwebview_freeze_image(None);
            self.native_sync_dirty = true;
            if already_warm {
                self.active_ready_at.get_or_insert_with(Instant::now);
                self.schedule_staggered_prewarm(cx);
            }
            // All AppKit `MacSceneDeck` + `WKWebView` sizing, recycling, loading, and presentation
            // updates run cleanly in the deferred post-paint `sync_native_wkwebview` pass.
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.sync_cef_pool_for_active(
                item,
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

        if self.fworld_engine_enabled
            && let Some(raw_slug) = self
                .state
                .active_item()
                .and_then(|it| it.resolve_fworld_slug(self.fworld_engine.store()))
        {
            self.fworld_failed_slugs.remove(&raw_slug);
            self.fworld_loading_slugs.remove(&raw_slug);
            self.fworld_fetching_slugs.remove(&raw_slug);
            self.deactivate_fworld_stage();
            self.sync_active_stage(cx);
            cx.notify();
            return;
        }

        if let Some(item) = self.state.active_item() {
            self.failed_prewarm_item_ids.remove(&item.id);
            #[cfg(target_os = "macos")]
            {
                self.outgoing_anim_until = None;
                self.swipe_anim_until = None;
                self.cover_fade_until = None;
                self.pending_cover_reveal_after_swipe = false;
                self.pending_poster_capture_item_id = None;
                self.force_reload_pending_item_id = Some(item.id.clone());
                if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = true;
                    slot.meta.preloaded_paused = false;
                    slot.meta.url.clear();
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if let Some(ref deck) = self.scene_deck {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                    } else {
                        slot.handle
                            .set_scene_presentation(SceneSlotPresentation::Parked);
                    }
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
    // Linux / Windows CEF 4-Tab Directional Lookahead Live Pool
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
    fn prepare_cef_slot_for_recycle(host: &Arc<CefEngineHost>, slot: &mut StageSlot<u64>) {
        let evict_js = scene_set_evicting_js(true);
        if slot.meta.preloaded_paused {
            // Slot was already suspended on swipe-out / prewarm pause — only mark intentional
            // eviction before recycled navigation so no false error fires, skipping redundant
            // `SCENE_SUSPEND_JS`.
            Self::eval_js_on_cef_tab(Arc::clone(host), slot.handle, evict_js);
        } else {
            let combined = format!("{SCENE_SUSPEND_JS}\n{evict_js}");
            Self::eval_js_on_cef_tab(Arc::clone(host), slot.handle, &combined);
            slot.meta.preloaded_paused = true;
        }
        // Unconditionally sleep every recycled tab so in-flight prewarms, finished/aborted
        // prewarms, and cold-jump tabs can never remain in `host.unthrottled_tabs` (`AwakeBackground`).
        // `sleep_pooled_tab` is an O(1) idempotent no-IPC check when already asleep.
        host.sleep_pooled_tab(slot.handle);
    }

    /// Clears `preloaded_paused` on any still-prewarming CEF slot that the immediately following
    /// `recycle_outside` / `insert_bound_and_recycle_outside` call is about to evict, BEFORE
    /// `pool.rs` resets `slot.is_prewarming = false` ahead of `on_recycle`. This guarantees
    /// `prepare_cef_slot_for_recycle` runs `SCENE_SUSPEND_JS\n{evict_js}` on evicted in-flight
    /// prewarm tabs without disturbing `preloaded_paused` on any surviving slot.
    #[cfg(not(target_os = "macos"))]
    fn unpause_evictable_prewarming_cef_slots(
        &mut self,
        keep_refs: &[&str],
        incoming_item_id: Option<&str>,
    ) {
        let mut kept_count = 0usize;
        for slot in self.cef_pool.iter_mut() {
            let replaced = incoming_item_id == Some(slot.meta.item_id.as_str());
            let kept = !replaced && keep_refs.contains(&slot.meta.item_id.as_str());
            if !kept {
                if slot.is_prewarming {
                    slot.meta.preloaded_paused = false;
                }
            } else {
                kept_count += 1;
            }
        }
        let incoming_kept = incoming_item_id.is_some_and(|id| keep_refs.contains(&id));
        let mut overflow =
            (kept_count + usize::from(incoming_kept)).saturating_sub(MAX_LIVE_POOL_SLOTS);
        let mut last_picked: Option<(u64, usize)> = None;
        while overflow > 0 {
            let mut oldest: Option<(u64, usize, &mut StageSlot<u64>)> = None;
            for (idx, slot) in self.cef_pool.iter_mut().enumerate() {
                let replaced = incoming_item_id == Some(slot.meta.item_id.as_str());
                if replaced || !keep_refs.contains(&slot.meta.item_id.as_str()) {
                    continue;
                }
                let key = (slot.meta.last_used_seq, idx);
                if last_picked.is_some_and(|prev| key <= prev) {
                    continue;
                }
                if oldest
                    .as_ref()
                    .is_none_or(|(best_seq, best_idx, _)| key < (*best_seq, *best_idx))
                {
                    oldest = Some((key.0, key.1, slot));
                }
            }
            let Some((seq, idx, slot)) = oldest else {
                break;
            };
            if slot.is_prewarming {
                slot.meta.preloaded_paused = false;
            }
            last_picked = Some((seq, idx));
            overflow -= 1;
        }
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
        let mut hidden_buf = [0u64; MAX_LIVE_POOL_SLOTS * 2];
        let mut hidden_len = 0usize;
        for slot in self.cef_pool.iter() {
            if slot.handle != active_tid && hidden_len < hidden_buf.len() {
                hidden_buf[hidden_len] = slot.handle;
                hidden_len += 1;
            }
        }
        self.cef_pool.for_each_recycled_mut(|_, tid| {
            if *tid != active_tid && hidden_len < hidden_buf.len() {
                hidden_buf[hidden_len] = *tid;
                hidden_len += 1;
            }
        });
        host.activate_pooled_tabs(active_tid, &hidden_buf[..hidden_len]);
        let host_owns_scroll = self.should_host_own_scroll_for_active();
        if is_warm || resume_js.is_some() {
            let scroll_own_js = scene_set_host_scroll_ownership_js(host_owns_scroll);
            let lock_js = scene_set_swipe_lock_until_js(now_epoch_ms().saturating_add(450));
            let mut combined_js = String::with_capacity(
                resume_js.map_or(0, str::len) + scroll_own_js.len() + lock_js.len() + 4,
            );
            if let Some(js) = resume_js {
                combined_js.push_str(js);
                combined_js.push('\n');
            }
            combined_js.push_str(scroll_own_js);
            combined_js.push('\n');
            combined_js.push_str(&lock_js);
            Self::eval_js_on_cef_tab(Arc::clone(&host), active_tid, &combined_js);
        }
        if let Some(ref surf) = self.cef_surface {
            let pal = self.palette;
            let lang = self.language_id.clone();
            surf.update(cx, |s, scx| {
                if !s.is_direct_game_input() {
                    s.set_direct_game_input(true);
                }
                if s.is_swipe_browse_passthrough() != host_owns_scroll {
                    s.set_swipe_browse_passthrough(host_owns_scroll);
                }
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
                surface.set_swipe_browse_passthrough(host_owns_scroll);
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
        let host_verified_ready = if is_headless_test_env() {
            let ready = self.cef_host.as_ref().is_some_and(|h| h.status().is_ready());
            if !ready {
                return;
            }
            true
        } else {
            false
        };
        let Some(host) = self.cef_host.clone() else {
            self.state.stage_loading = false;
            self.state.stage_error =
                Some("Browser engine unavailable on this platform".to_string());
            return;
        };

        // Borrow `[N, N+dir, N+2*dir, N-dir]` IDs directly from `visible_items_arc` without
        // deep-cloning `ImmersiveFeedItem` structs on the swipe hot path.
        let visible_items = self.state.visible_items_arc();
        let mut keep_buf = [""; MAX_LIVE_POOL_SLOTS + 1];
        let mut keep_len = 0usize;
        let len = visible_items.len();
        if len > 0 {
            let cur = self.state.active_index.min(len - 1);
            let sign: isize = if self.last_swipe_dir < 0 { -1 } else { 1 };
            let n = len as isize;
            for off in [0isize, sign, sign * 2, -sign] {
                if keep_len >= MAX_LIVE_POOL_SLOTS {
                    break;
                }
                let idx = (((cur as isize + off) % n) + n) as usize % len;
                if let Some(cand) = visible_items.get(idx)
                    && !keep_buf[..keep_len].contains(&cand.id.as_str())
                {
                    keep_buf[keep_len] = cand.id.as_str();
                    keep_len += 1;
                }
            }
        }
        if !keep_buf[..keep_len].contains(&item.id.as_str()) {
            keep_buf.copy_within(0..keep_len, 1);
            keep_buf[0] = item.id.as_str();
            keep_len += 1;
        }
        let keep_refs = &keep_buf[..keep_len];

        // Recycle loopback tabs outside `[N-dir, N, N+dir, N+2*dir]` instead of destroying/spawning
        // CEF renderer processes (`SP-F10`). Only third-party `is_hosted` tabs close on eviction.
        self.unpause_evictable_prewarming_cef_slots(keep_refs, None);
        let displaced_hosted = self.cef_pool.recycle_outside(keep_refs, |slot| {
            Self::prepare_cef_slot_for_recycle(&host, slot);
        });
        for evicted in displaced_hosted {
            Self::eval_js_on_cef_tab(Arc::clone(&host), evicted.handle, scene_set_evicting_js(true));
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
                } else if !warm && slot.meta.preloaded_paused {
                    // Mid-prewarm promotion (`SP-F05`): clear `?preload=1` and resume immediately
                    // before Frame 1 arrives in a single batched CDP evaluation (symmetric with
                    // macOS mid-prewarm promotion).
                    slot.meta.preloaded_paused = false;
                    let clear_js = scene_clear_preload_flag_js();
                    let resume_now =
                        scene_resume_view_js(self.state.is_muted, item.should_autoplay_tour());
                    let combined = format!("{clear_js}\n{resume_now}");
                    Self::eval_js_on_cef_tab(Arc::clone(&host), tid, &combined);
                    None
                } else {
                    None
                };
                (tid, warm, resume)
            }
        } else {
            let (slot_idx, tid) = if !is_hosted
                && let Some((idx, recycled_tid)) = self.cef_pool.take_recycled_handle()
            {
                let _ = host.navigate(recycled_tid, url, false);
                (idx, recycled_tid)
            } else {
                let idx = self.cef_pool.allocate_slot_idx();
                let new_tid = host.open_tab_with_options(
                    url,
                    OpenTabOptions::default().with_background(false),
                );
                (idx, new_tid)
            };
            let meta = PooledSlotMeta {
                item_id: item.id.clone(),
                slug: item.stage_slug(),
                url: url.to_string(),
                is_hosted,
                warm_ready: is_hosted,
                preloaded_paused: false,
                last_used_seq: 0,
            };
            self.unpause_evictable_prewarming_cef_slots(keep_refs, Some(&item.id));
            let displaced = self.cef_pool.insert_bound_and_recycle_outside(
                slot_idx,
                !is_hosted,
                meta,
                tid,
                keep_refs,
                |slot| {
                    Self::prepare_cef_slot_for_recycle(&host, slot);
                },
            );
            for evicted in displaced {
                Self::eval_js_on_cef_tab(
                    Arc::clone(&host),
                    evicted.handle,
                    scene_set_evicting_js(true),
                );
                host.close_tab(evicted.handle);
            }
            (tid, is_hosted, None)
        };

        self.cef_pool.touch(&item.id);
        self.loaded_stage_url = url.to_string();
        self.state.scene_ready = is_warm;
        self.state.stage_loading = !is_warm;
        self.state.stage_error = None;

        self.activate_cef_pool_tab(active_tid, is_warm, resume_js.as_deref(), cx);

        if self.state.stage_loading && !host_verified_ready {
            match host.status() {
                EngineStatus::NotInstalled
                | EngineStatus::Unsupported
                | EngineStatus::Failed(_) => {
                    self.state.stage_loading = false;
                }
                _ => {}
            }
        }

        if is_warm {
            self.active_ready_at.get_or_insert_with(Instant::now);
            self.schedule_staggered_prewarm(cx);
        }
    }

    /// Restores CEF engine visibility strictly to `active_tid` after reusing an existing tab via
    /// `host.navigate(bg_tid, ...)` (which inserts `bg_tid` into `engine.visible_tabs` via
    /// `ensure_tab_awake_for_interaction`). Excludes `bg_tid` from `hidden_buf` so `bg_tid`
    /// remains in `host.unthrottled_tabs` (`TabRenderMode::AwakeBackground`, 15 FPS) and sleeps
    /// cleanly to `TabRenderMode::Hidden` (`1 FPS`, `was_hidden(1)`) on `sleep_pooled_tab`.
    #[cfg(not(target_os = "macos"))]
    fn restore_cef_visible_tab_for_background_prewarm(
        &mut self,
        host: &Arc<CefEngineHost>,
        active_tid: u64,
        bg_tid: u64,
    ) {
        let mut hidden_buf = [0u64; MAX_LIVE_POOL_SLOTS * 2];
        let mut hidden_len = 0usize;
        for slot in self.cef_pool.iter() {
            if slot.handle != active_tid
                && slot.handle != bg_tid
                && hidden_len < hidden_buf.len()
            {
                hidden_buf[hidden_len] = slot.handle;
                hidden_len += 1;
            }
        }
        self.cef_pool.for_each_recycled_mut(|_, tid| {
            if *tid != active_tid && *tid != bg_tid && hidden_len < hidden_buf.len() {
                hidden_buf[hidden_len] = *tid;
                hidden_len += 1;
            }
        });
        host.activate_pooled_tabs(active_tid, &hidden_buf[..hidden_len]);
    }

    #[cfg(not(target_os = "macos"))]
    fn prewarm_neighbor_cef_if_applicable(&mut self, cx: &mut Context<Self>) {
        if is_headless_test_env() || !self.can_start_neighbor_prewarm() {
            return;
        }
        let Some(host) = self.cef_host.clone() else {
            return;
        };
        let Some(active) = self.state.active_item() else {
            return;
        };
        // Never allow two background slots to compile shaders concurrently!
        if self.cef_pool.has_background_slot_prewarming(Some(&active.id)) {
            return;
        }
        let active_tid = self.cef_pool.get(&active.id).map(|s| s.handle);
        let mut keep_owned = self.state.live_pool_keep_ids(self.last_swipe_dir);
        if !keep_owned.iter().any(|k| k == &active.id) {
            keep_owned.insert(0, active.id.clone());
        }
        for candidate in self
            .state
            .directional_lookahead_items(self.last_swipe_dir)
            .into_iter()
            .take(MAX_BACKGROUND_PREWARM_DEPTH)
        {
            if candidate.id == active.id {
                continue;
            }
            if self.resolve_fworld_slug_for_item(&candidate).is_some() {
                continue;
            }
            if self.cef_pool.is_warm_ready(&candidate.id)
                || self.failed_prewarm_item_ids.contains(&candidate.id)
            {
                continue;
            }
            if let Some(existing_slot) = self.cef_pool.get(&candidate.id) {
                if !existing_slot.meta.warm_ready && !existing_slot.is_prewarming {
                    let existing_tid = existing_slot.handle;
                    let Some(ActiveStageTarget::Loopback(preload_url)) =
                        self.resolve_stage_target_for_item(&candidate, true)
                    else {
                        if candidate.is_hosted_url_plugin() {
                            continue;
                        }
                        break;
                    };
                    if let Some(a_tid) = active_tid {
                        if let Some(slot) = self.cef_pool.get_mut(&candidate.id) {
                            slot.is_prewarming = true;
                            slot.meta.preloaded_paused = true;
                            slot.meta.url = preload_url.clone();
                        }
                        host.set_tab_unthrottled(existing_tid, true);
                        let _ = host.navigate(existing_tid, &preload_url, false);
                        self.restore_cef_visible_tab_for_background_prewarm(
                            &host,
                            a_tid,
                            existing_tid,
                        );
                    } else {
                        // Active slide is non-CEF (e.g. `.fworld`): cannot strip `existing_tid`
                        // from `engine.visible_tabs` via `activate_pooled_tabs` after `navigate`.
                        // Replace with a strict `with_background(true)` tab so it stays strictly
                        // in `AwakeBackground` (15 FPS) and sleeps cleanly on `sleep_pooled_tab`.
                        Self::eval_js_on_cef_tab(
                            Arc::clone(&host),
                            existing_tid,
                            scene_set_evicting_js(true),
                        );
                        host.close_tab(existing_tid);
                        let new_tid = host.open_tab_with_options(
                            &preload_url,
                            OpenTabOptions::default().with_background(true),
                        );
                        if let Some(slot) = self.cef_pool.get_mut(&candidate.id) {
                            slot.handle = new_tid;
                            slot.is_prewarming = true;
                            slot.meta.preloaded_paused = true;
                            slot.meta.url = preload_url;
                        }
                    }
                    self.schedule_background_prewarm_watchdog(candidate.id.clone(), cx);
                }
                break;
            }
            let Some(ActiveStageTarget::Loopback(preload_url)) =
                self.resolve_stage_target_for_item(&candidate, true)
            else {
                if candidate.is_hosted_url_plugin() {
                    continue;
                }
                break;
            };
            if !keep_owned.iter().any(|k| k == &candidate.id) {
                keep_owned.push(candidate.id.clone());
            }
            let keep_refs: Vec<&str> = keep_owned.iter().map(String::as_str).collect();
            let (slot_idx, bg_tid, restore_active_tid) =
                match (active_tid, self.cef_pool.take_recycled_handle()) {
                    (Some(a_tid), Some((idx, recycled_tid))) => {
                        host.set_tab_unthrottled(recycled_tid, true);
                        let _ = host.navigate(recycled_tid, &preload_url, false);
                        (idx, recycled_tid, Some(a_tid))
                    }
                    (None, Some((idx, recycled_tid))) => {
                        // Active slide is non-CEF (e.g. `.fworld`): close the idle recycled tab
                        // and open a strict `with_background(true)` tab in its `slot_idx` so it
                        // never enters `engine.visible_tabs` and stays in `AwakeBackground` (15 FPS).
                        Self::eval_js_on_cef_tab(
                            Arc::clone(&host),
                            recycled_tid,
                            scene_set_evicting_js(true),
                        );
                        host.close_tab(recycled_tid);
                        let new_tid = host.open_tab_with_options(
                            &preload_url,
                            OpenTabOptions::default().with_background(true),
                        );
                        (idx, new_tid, None)
                    }
                    (_, None) => {
                        let idx = self.cef_pool.allocate_slot_idx();
                        let new_tid = host.open_tab_with_options(
                            &preload_url,
                            OpenTabOptions::default().with_background(true),
                        );
                        (idx, new_tid, None)
                    }
                };
            let meta = PooledSlotMeta {
                item_id: candidate.id.clone(),
                slug: candidate.stage_slug(),
                url: preload_url,
                is_hosted: false,
                warm_ready: false,
                preloaded_paused: true,
                last_used_seq: 0,
            };
            self.unpause_evictable_prewarming_cef_slots(&keep_refs, Some(&candidate.id));
            let displaced = self.cef_pool.insert_bound_and_recycle_outside(
                slot_idx,
                true,
                meta,
                bg_tid,
                &keep_refs,
                |slot| {
                    Self::prepare_cef_slot_for_recycle(&host, slot);
                },
            );
            for evicted in displaced {
                Self::eval_js_on_cef_tab(
                    Arc::clone(&host),
                    evicted.handle,
                    scene_set_evicting_js(true),
                );
                host.close_tab(evicted.handle);
            }
            if let Some(a_tid) = restore_active_tid {
                self.restore_cef_visible_tab_for_background_prewarm(&host, a_tid, bg_tid);
            }
            self.schedule_background_prewarm_watchdog(candidate.id.clone(), cx);
            break;
        }
    }

    #[cfg(target_os = "macos")]
    fn prewarm_neighbor_cef_if_applicable(&mut self, _cx: &mut Context<Self>) {}

    // -------------------------------------------------------------------------
    // macOS Native WKWebView 4-Slot Fixed Recycling Pool + Hardware MacSceneDeck
    // -------------------------------------------------------------------------

    #[cfg(target_os = "macos")]
    fn park_and_release_recycled_slot(
        deck: Option<&MacSceneDeck>,
        slot: &mut StageSlot<EmbeddedWkWebView>,
        bounds: Bounds<Pixels>,
    ) {
        // Suspend rAF and mark intentional eviction so WebKit's clean page navigation frees GPU
        // memory naturally WITHOUT triggering synchronous loseContext stalls or false errors (`SP-F05`, `SP-F09`).
        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
        slot.handle.evaluate_js(scene_set_evicting_js(true));
        slot.handle.set_host_scroll_swipe_enabled(false);
        slot.handle.set_allow_first_responder(false);
        slot.handle.set_media_suspended(true);
        if let Some(d) = deck {
            d.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
        } else {
            slot.handle
                .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
        }
    }

    #[cfg(target_os = "macos")]
    fn destroy_hosted_slots(slots: Vec<StageSlot<EmbeddedWkWebView>>) {
        for mut evicted in slots {
            evicted.handle.evaluate_js(scene_set_evicting_js(true));
            evicted.handle.evaluate_js(SCENE_SUSPEND_JS);
            evicted.handle.set_host_scroll_swipe_enabled(false);
            evicted.handle.set_allow_first_responder(false);
            evicted.handle.set_media_suspended(true);
            evicted
                .handle
                .set_scene_presentation(SceneSlotPresentation::Parked);
            evicted.handle.destroy();
        }
    }

    /// Spawns ONE permanent wakeup listener per fixed `slot_idx` so recycling a pooled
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
                        let Some((slot_item_id, events, scroll_events, snap_opt)) =
                            this.wk_pool.get_by_slot_idx(slot_idx).map(|slot| {
                                (
                                    slot.meta.item_id.clone(),
                                    slot.handle.drain_webview_events(),
                                    slot.handle.drain_native_scroll_events(),
                                    slot.handle.take_pending_bgra_snapshot(),
                                )
                            })
                        else {
                            // If this handle is currently parked in the spare recycler, drain any
                            // trailing events quietly without triggering a UI render.
                            if let Some(spare) = this.wk_pool.get_recycled_mut_by_slot_idx(slot_idx)
                            {
                                let _ = spare.drain_webview_events();
                                let _ = spare.drain_native_scroll_events();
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
                        for scroll_ev in scroll_events {
                            if is_active && !this.is_stage_occluded() {
                                this.handle_native_wk_scroll_event(scroll_ev, cx);
                            }
                        }
                        let is_active_after_scroll = this
                            .state
                            .active_item()
                            .is_some_and(|it| it.id == slot_item_id);
                        for ev in events {
                            if this.handle_wkwebview_slot_event(
                                &slot_item_id,
                                is_active_after_scroll,
                                ev,
                                cx,
                            ) {
                                should_notify = true;
                            }
                        }
                        if let Some(snap) = snap_opt {
                            let is_poster_capture = !this.is_stage_occluded()
                                && this
                                    .pending_poster_capture_item_id
                                    .as_ref()
                                    .is_some_and(|(iid, _)| iid == &slot_item_id);
                            if is_poster_capture {
                                if let Some((cap_item_id, cap_poster_key)) =
                                    this.pending_poster_capture_item_id.take()
                                {
                                    let poster_cache = Arc::clone(&this.poster_cache);
                                    let width = snap.width;
                                    let height = snap.height;
                                    let bgra = snap.bgra;
                                    cx.spawn(async move |weak_cap: WeakEntity<Self>, app_cap: &mut AsyncApp| {
                                        let jpeg_opt = app_cap
                                            .background_executor()
                                            .spawn(async move {
                                                let jpeg = encode_bgra_snapshot_to_poster_jpeg(
                                                    width, height, bgra,
                                                )?;
                                                poster_cache
                                                    .put_poster_jpeg(&cap_poster_key, jpeg.clone());
                                                Some(Arc::new(jpeg))
                                            })
                                            .await;
                                        if let Some(jpeg_arc) = jpeg_opt {
                                            let _ = weak_cap.update(app_cap, |ws, _| {
                                                ws.state.cache_plugin_cover_bytes(
                                                    &cap_item_id,
                                                    Arc::clone(&jpeg_arc),
                                                );
                                                if let Some(ref deck) = ws.scene_deck {
                                                    deck.predecode_poster(jpeg_arc.as_slice());
                                                }
                                            });
                                        }
                                    })
                                    .detach();
                                }
                            } else if is_active {
                                if let Some(rgba) = image::RgbaImage::from_raw(
                                    snap.width,
                                    snap.height,
                                    snap.bgra,
                                ) {
                                    this.set_wkwebview_freeze_image(Some(Arc::new(
                                        RenderImage::new(vec![image::Frame::new(rgba)]),
                                    )));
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

    /// Handles native hardware `GPUIWKWebView::scrollWheel:` drag & velocity-seeded swipe commits
    /// directly from AppKit `NSEvent` with 0ms JS round-trip and zero momentum double-jumps (`SP-F07`).
    #[cfg(target_os = "macos")]
    fn handle_native_wk_scroll_event(
        &mut self,
        ev: NativeSceneScrollEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            NativeSceneScrollEvent::Drag { offset_y_x100 } => {
                let offset_y = f64::from(offset_y_x100) / 100.0;
                if let Some(ref deck) = self.scene_deck {
                    let active_wv = self
                        .state
                        .active_item()
                        .and_then(|it| self.wk_pool.get(&it.id))
                        .map(|s| &s.handle);
                    deck.set_interactive_drag(active_wv, offset_y);
                }
            }
            NativeSceneScrollEvent::SwipeCommit {
                direction,
                velocity_x100,
                drag_offset_y_x100,
            } => {
                let prev_active_id = self.state.active_item().map(|it| it.id);
                let stepped = if direction >= 0 {
                    self.state.step_next()
                } else {
                    self.state.step_prev()
                };
                if stepped {
                    let dir = if direction >= 0 { 1 } else { -1 };
                    self.last_swipe_dir = dir;
                    self.state.arm_external_wheel_swipe_cooldown(dir);
                    self.transition_to_current_slide_macos_with_gesture(
                        prev_active_id,
                        dir,
                        f64::from(velocity_x100) / 100.0,
                        f64::from(drag_offset_y_x100) / 100.0,
                        cx,
                    );
                } else if let Some(ref deck) = self.scene_deck {
                    let active_wv = self
                        .state
                        .active_item()
                        .and_then(|it| self.wk_pool.get(&it.id))
                        .map(|s| &s.handle);
                    deck.set_interactive_drag(active_wv, 0.0);
                }
            }
        }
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
                        if let Some(ref deck) = this.scene_deck {
                            deck.set_slot_presentation(
                                &slot.handle,
                                SceneSlotPresentation::Active,
                            );
                            deck.reveal_active_crossfade(90);
                            this.cover_fade_until =
                                Some(Instant::now() + std::time::Duration::from_millis(110));
                        }
                        this.native_sync_dirty = true;
                        this.schedule_staggered_prewarm(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Eagerly pre-allocates ONE spare shared-store loopback `WKWebView` off the swipe hot path
    /// once active slide `N` is warm and settled, eliminating cold WebView creation stalls during
    /// swipe (`SP-F08`, `SP-F09`).
    #[cfg(target_os = "macos")]
    fn preallocate_wk_pool_spare_slot(&mut self, window: &Window, cx: &mut Context<Self>) {
        if is_headless_test_env()
            || self.wk_pool.total_allocated_handles() >= 3
            || self.wk_pool.recycled_count() > 0
        {
            return;
        }
        let idx = self.wk_pool.allocate_slot_idx();
        let cfg = WkWebViewConfig::scene_loopback_pooled();
        let attached = if let Some(ref deck) = self.scene_deck {
            EmbeddedWkWebView::attach_to_scene_deck(deck, cfg)
        } else {
            EmbeddedWkWebView::attach_with_config(window, cfg)
        };
        let Some((mut wv, wakeup_rx)) = attached else {
            return;
        };
        wv.set_auto_claim_on_click(true);
        wv.set_host_scroll_swipe_enabled(false);
        wv.set_allow_first_responder(false);
        wv.set_media_suspended(true);
        if let Some(ref deck) = self.scene_deck {
            deck.set_slot_presentation(&wv, SceneSlotPresentation::Parked);
        } else {
            wv.set_scene_presentation(SceneSlotPresentation::Parked);
        }
        Self::spawn_wk_slot_wakeup_listener(idx, wakeup_rx, cx);
        self.wk_pool.push_recycled_handle(idx, wv);
    }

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
        let deck_ref = self.scene_deck.as_ref();
        let displaced_hosted = self.wk_pool.recycle_outside(keep_refs, |slot| {
            Self::park_and_release_recycled_slot(deck_ref, slot, bounds);
        });
        Self::destroy_hosted_slots(displaced_hosted);

        let (url, is_hosted) = match target {
            ActiveStageTarget::Loopback(u) => (u.clone(), false),
            ActiveStageTarget::HostedWeb { url, .. } => (url.clone(), true),
        };

        let (slot_idx, mut wv, reused_from_pool) = if !is_hosted {
            if let Some((idx, handle)) = self.wk_pool.take_recycled_handle() {
                if let Some(ref deck) = self.scene_deck {
                    deck.attach_webview(&handle);
                }
                (idx, handle, true)
            } else {
                let idx = self.wk_pool.allocate_slot_idx();
                // Consolidate all loopback `.fapp` slots onto ONE shared persistent loopback
                // `WKWebsiteDataStore` (`SP-F09`) for 100% Three.js/JSC/Metal shader cache sharing.
                let cfg = WkWebViewConfig::scene_loopback_pooled();
                let attached = if let Some(ref deck) = self.scene_deck {
                    EmbeddedWkWebView::attach_to_scene_deck(deck, cfg)
                } else {
                    EmbeddedWkWebView::attach_with_config(window, cfg)
                };
                let Some((wv, wakeup_rx)) = attached else {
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
            let attached = if let Some(ref deck) = self.scene_deck {
                EmbeddedWkWebView::attach_to_scene_deck(deck, cfg)
            } else {
                EmbeddedWkWebView::attach_with_config(window, cfg)
            };
            let Some((wv, wakeup_rx)) = attached else {
                return false;
            };
            wv.set_auto_claim_on_click(true);
            Self::spawn_wk_slot_wakeup_listener(idx, wakeup_rx, cx);
            (idx, wv, false)
        };

        let swipe_in_flight = self.is_swipe_anim_active();
        let initial_pres = if preload || self.scene_deck.is_none() || swipe_in_flight {
            SceneSlotPresentation::Prewarming
        } else {
            SceneSlotPresentation::Active
        };
        wv.set_popover_passthrough(true);
        wv.set_host_scroll_swipe_enabled(false);
        wv.set_allow_first_responder(false);
        wv.set_media_suspended(true);
        if let Some(ref deck) = self.scene_deck {
            deck.set_slot_presentation(&wv, initial_pres);
        } else {
            wv.sync_scene_bounds(bounds, initial_pres);
        }

        let ok = if force_reload {
            wv.force_load_url(&url)
        } else {
            wv.load_url_cached(&url)
        };
        if !ok {
            if let Some(ref deck) = self.scene_deck {
                deck.set_slot_presentation(&wv, SceneSlotPresentation::Parked);
            } else {
                wv.set_scene_presentation(SceneSlotPresentation::Parked);
            }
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
        let deck_ref = self.scene_deck.as_ref();
        let to_destroy = self.wk_pool.insert_bound_and_recycle_outside(
            slot_idx,
            true,
            meta,
            wv,
            keep_refs,
            |slot| Self::park_and_release_recycled_slot(deck_ref, slot, bounds),
        );
        Self::destroy_hosted_slots(to_destroy);
        true
    }

    /// Deferred post-paint native `MacSceneDeck` + `WKWebView` synchronizer (invoked exclusively
    /// via `window.defer`, NEVER synchronously inside GPUI's `canvas` `paint()` pass).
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
        // Lazily attach the single clipped CoreAnimation hardware `MacSceneDeck` container once.
        if self.scene_deck.is_none() {
            if let Some(parent_addr) = EmbeddedWkWebView::window_parent_ns_view_addr(window) {
                self.scene_deck = MacSceneDeck::attach_to_parent_ns_view_addr(parent_addr);
                if let Some(ref deck) = self.scene_deck {
                    for slot in self.wk_pool.iter_mut() {
                        deck.attach_webview(&slot.handle);
                    }
                    self.wk_pool.for_each_recycled_mut(|_, handle| {
                        deck.attach_webview(handle);
                    });
                }
            }
        }

        let active_item = self.state.active_item();

        // Sync `MacSceneDeck` viewport frame & visibility atomically.
        if let Some(ref deck) = self.scene_deck {
            deck.sync_frame(bounds, show_native);
        }

        // Expire completed animation guards before reconciling slot/cover states.
        let swipe_active = self.is_swipe_anim_active();
        let fade_active = self.is_cover_fade_active();
        if let Some((_, until)) = &self.outgoing_anim_until {
            if Instant::now() >= *until {
                self.outgoing_anim_until = None;
            }
        }
        let animating_out_id = self
            .outgoing_anim_until
            .as_ref()
            .map(|(id, _)| id.clone());

        let mut keep_ids = self.state.live_pool_keep_ids(self.last_swipe_dir);
        if let Some(ref a) = active_item
            && !keep_ids.contains(&a.id)
        {
            keep_ids.insert(0, a.id.clone());
        }
        if let Some(ref out_id) = animating_out_id
            && !keep_ids.contains(out_id)
        {
            keep_ids.push(out_id.clone());
        }
        let keep_refs: Vec<&str> = keep_ids.iter().map(String::as_str).collect();

        // 1. Recycle loopback slots outside `[N - dir, N, N + dir, N + 2*dir]` (ZERO `WKWebView` destruction!).
        let deck_ref = self.scene_deck.as_ref();
        let displaced_hosted = self.wk_pool.recycle_outside(&keep_refs, |slot| {
            Self::park_and_release_recycled_slot(deck_ref, slot, bounds);
        });
        Self::destroy_hosted_slots(displaced_hosted);

        // Keep recycled spare handles strictly parked inside the deck.
        let deck_ref = self.scene_deck.as_ref();
        self.wk_pool.for_each_recycled_mut(|_, handle| {
            handle.set_host_scroll_swipe_enabled(false);
            handle.set_allow_first_responder(false);
            handle.set_media_suspended(true);
            if let Some(d) = deck_ref {
                d.set_slot_presentation(handle, SceneSlotPresentation::Parked);
            } else {
                handle.sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
            }
        });

        let popover_passthrough = self.popover_passthrough;
        let active_id_ref = active_item.as_ref().map(|a| a.id.as_str());
        let allow_bg_prewarm = show_native && self.can_start_neighbor_prewarm();
        let warm_standby_id = self.warm_standby_neighbor_item_id();

        // 2. Keep all non-active slots strictly sized & silent (`Prewarming` only when `N + dir`
        //    is actively rendering Frame 1; `WarmStandby` keeps warm `N + dir` IOSurface resident
        //    behind opaque Active; never interrupt an in-flight outgoing swipe animation).
        let deck_ref = self.scene_deck.as_ref();
        for slot in self.wk_pool.iter_mut() {
            if active_id_ref != Some(slot.meta.item_id.as_str()) {
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if animating_out_id.as_deref() == Some(slot.meta.item_id.as_str()) {
                    continue;
                }
                let pres = if allow_bg_prewarm && slot.is_prewarming && !slot.meta.warm_ready {
                    SceneSlotPresentation::Prewarming
                } else if show_native
                    && slot.meta.warm_ready
                    && warm_standby_id.as_deref() == Some(slot.meta.item_id.as_str())
                {
                    slot.is_prewarming = false;
                    SceneSlotPresentation::WarmStandby
                } else {
                    slot.is_prewarming = false;
                    SceneSlotPresentation::Parked
                };
                if let Some(d) = deck_ref {
                    d.set_slot_presentation(&slot.handle, pres);
                } else {
                    slot.handle.sync_scene_bounds(bounds, pres);
                }
            }
        }

        if !show_native {
            let deck_ref = self.scene_deck.as_ref();
            for slot in self.wk_pool.iter_mut() {
                slot.is_prewarming = false;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if let Some(d) = deck_ref {
                    d.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                } else {
                    slot.handle
                        .sync_scene_bounds(bounds, SceneSlotPresentation::Parked);
                }
            }
            return;
        }

        let Some(active) = active_item else {
            return;
        };

        let Some(target) = self.active_stage_target() else {
            if !swipe_active {
                let poster = self.resolve_item_poster_bytes(&active);
                let subtitle = self.loading_subtitle_for_item(&active);
                if let Some(ref deck) = self.scene_deck {
                    deck.set_cover_state(
                        poster.as_deref().map(Vec::as_slice),
                        Some(&active.title),
                        Some(&subtitle),
                        true,
                    );
                }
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

        // Rapid-swipe cold-nav debounce (`SP-F08`): skip cold WKWebView binding/navigation until
        // the user pauses briefly on this slide so rapid swipes glide posters at 120Hz.
        if !explicit_reload
            && !self.wk_pool.contains_item(&active.id)
            && self.pending_cold_nav_item_id.as_deref() == Some(active.id.as_str())
        {
            return;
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
                self.native_sync_dirty = true;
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
        let host_owns_scroll = self.should_host_own_scroll_for_active();

        let needs_cold_cover = !swipe_active
            && self
                .wk_pool
                .get(&active.id)
                .is_none_or(|s| {
                    explicit_reload
                        || canonical_stage_route_key(&s.meta.url) != target_route
                        || !s.meta.warm_ready
                });
        let active_poster = if needs_cold_cover {
            self.resolve_item_poster_bytes(&active)
        } else {
            None
        };
        let active_subtitle = if needs_cold_cover {
            Some(self.loading_subtitle_for_item(&active))
        } else {
            None
        };

        if let Some(slot) = self.wk_pool.get_mut(&active.id) {
            let route_changed = canonical_stage_route_key(&slot.meta.url) != target_route;
            if explicit_reload || route_changed {
                slot.meta.warm_ready = false;
                slot.is_prewarming = true;
                slot.meta.preloaded_paused = false;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_popover_passthrough(true);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                let cold_pres = if swipe_active {
                    SceneSlotPresentation::Prewarming
                } else {
                    SceneSlotPresentation::Active
                };
                if let Some(ref deck) = self.scene_deck {
                    if !swipe_active {
                        deck.set_cover_state(
                            active_poster.as_deref().map(Vec::as_slice),
                            Some(&active.title),
                            active_subtitle.as_deref(),
                            true,
                        );
                    }
                    deck.set_slot_presentation(&slot.handle, cold_pres);
                } else {
                    slot.handle
                        .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                }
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
            if !load_failed && active_is_warm {
                slot.is_prewarming = false;
                slot.handle.set_popover_passthrough(popover_passthrough);
                if let Some(ref deck) = self.scene_deck {
                    // Never cancel an active swipe spring or crossfade reveal!
                    if !swipe_active {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Active);
                        if self.pending_cover_reveal_after_swipe {
                            self.pending_cover_reveal_after_swipe = false;
                            deck.reveal_active_crossfade(90);
                            self.cover_fade_until =
                                Some(Instant::now() + std::time::Duration::from_millis(110));
                        } else if !fade_active {
                            deck.set_cover_state(None, None, None, false);
                        }
                    }
                } else {
                    slot.handle
                        .sync_scene_bounds(bounds, SceneSlotPresentation::Active);
                }
                if !swipe_active {
                    slot.handle.set_host_scroll_swipe_enabled(host_owns_scroll);
                    slot.handle.set_media_suspended(is_muted);
                    slot.handle.set_allow_first_responder(allow_input);
                    if allow_input && self.pending_focus_claim {
                        slot.handle.claim_first_responder();
                        self.pending_focus_claim = false;
                    }
                    if slot.meta.preloaded_paused {
                        slot.meta.preloaded_paused = false;
                        let resume_js = build_scene_resume_and_focus_js_with_tour(
                            is_muted, dpr_param, auto_tour,
                        );
                        slot.handle.evaluate_js(&resume_js);
                        slot.handle
                            .evaluate_js(scene_set_host_scroll_ownership_js(host_owns_scroll));
                    }
                }
            } else if !load_failed {
                if slot.meta.preloaded_paused {
                    slot.meta.preloaded_paused = false;
                    slot.handle.evaluate_js(scene_clear_preload_flag_js());
                }
                slot.is_prewarming = true;
                slot.handle.set_host_scroll_swipe_enabled(false);
                slot.handle.set_popover_passthrough(true);
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                if let Some(ref deck) = self.scene_deck {
                    if swipe_active {
                        deck.set_slot_presentation(
                            &slot.handle,
                            SceneSlotPresentation::Prewarming,
                        );
                    } else {
                        deck.set_cover_state(
                            active_poster.as_deref().map(Vec::as_slice),
                            Some(&active.title),
                            active_subtitle.as_deref(),
                            true,
                        );
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Active);
                    }
                } else {
                    slot.handle
                        .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                }
            }
        }
        self.wk_pool.touch(&active.id);

        if load_failed {
            self.state.stage_loading = false;
            self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
            self.native_sync_dirty = true;
            cx.notify();
            return;
        }

        // 4. Eager spare slot pre-allocation off the swipe hot path (`SP-F08`) + 1-Deep
        //    Stable-FPS-Gated Prewarm (`N + dir` only, >= 1200ms, >= 35 FPS, 6s watchdog, `SP-F09`).
        if active_is_warm {
            if !swipe_active {
                self.preallocate_wk_pool_spare_slot(window, cx);
            }
            self.active_ready_at.get_or_insert_with(Instant::now);
            self.schedule_staggered_prewarm(cx);
            if self.can_start_neighbor_prewarm()
                && !self.wk_pool.has_background_slot_prewarming(Some(&active.id))
            {
                for target_neighbor in self
                    .state
                    .directional_lookahead_items(self.last_swipe_dir)
                    .into_iter()
                    .take(MAX_BACKGROUND_PREWARM_DEPTH)
                {
                    if self.resolve_fworld_slug_for_item(&target_neighbor).is_some() {
                        continue;
                    }
                    if self.wk_pool.is_warm_ready(&target_neighbor.id)
                        || self.failed_prewarm_item_ids.contains(&target_neighbor.id)
                    {
                        continue;
                    }
                    if let Some(slot) = self.wk_pool.get_mut(&target_neighbor.id) {
                        if !slot.meta.warm_ready && !slot.is_prewarming {
                            slot.is_prewarming = true;
                            slot.handle.set_host_scroll_swipe_enabled(false);
                            slot.handle.set_allow_first_responder(false);
                            slot.handle.set_media_suspended(true);
                            if let Some(ref deck) = self.scene_deck {
                                deck.set_slot_presentation(
                                    &slot.handle,
                                    SceneSlotPresentation::Prewarming,
                                );
                            } else {
                                slot.handle
                                    .sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
                            }
                            self.schedule_background_prewarm_watchdog(
                                target_neighbor.id.clone(),
                                cx,
                            );
                            cx.notify();
                        }
                        break;
                    }
                    if let Some(next_target @ ActiveStageTarget::Loopback(_)) =
                        self.resolve_stage_target_for_item(&target_neighbor, true)
                    {
                        if self.bind_or_recycle_wk_pool_slot(
                            window,
                            &target_neighbor,
                            &next_target,
                            bounds,
                            true,
                            false,
                            &keep_refs,
                            cx,
                        ) {
                            self.schedule_background_prewarm_watchdog(
                                target_neighbor.id.clone(),
                                cx,
                            );
                            cx.notify();
                        }
                        break;
                    }
                    if target_neighbor.is_hosted_url_plugin() {
                        continue;
                    }
                    break;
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
            WkWebViewEvent::SceneBridgeJson { payload_json } => {
                if let Some(bridge_ev) = parse_scene_bridge_event_json(&payload_json) {
                    self.handle_scene_bridge_event(bridge_ev, cx);
                }
                false
            }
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
                        let swipe_active = self.is_swipe_anim_active();
                        let mut did_reveal_crossfade = false;
                        if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                            slot.meta.warm_ready = true;
                            slot.is_prewarming = false;
                            if !is_active {
                                slot.meta.preloaded_paused = true;
                                slot.handle.set_host_scroll_swipe_enabled(false);
                                slot.handle.set_allow_first_responder(false);
                                slot.handle.set_media_suspended(true);
                                if let Some(ref deck) = self.scene_deck {
                                    deck.set_slot_presentation(
                                        &slot.handle,
                                        SceneSlotPresentation::Parked,
                                    );
                                } else {
                                    slot.handle
                                        .set_scene_presentation(SceneSlotPresentation::Parked);
                                }
                            } else if let Some(ref deck) = self.scene_deck {
                                if swipe_active {
                                    self.pending_cover_reveal_after_swipe = true;
                                } else {
                                    deck.set_slot_presentation(
                                        &slot.handle,
                                        SceneSlotPresentation::Active,
                                    );
                                    deck.reveal_active_crossfade(90);
                                    did_reveal_crossfade = true;
                                }
                            }
                        }
                        if did_reveal_crossfade {
                            self.cover_fade_until =
                                Some(Instant::now() + std::time::Duration::from_millis(110));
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
                    // NOT that Three.js / WebGL finished! Wait strictly for `FirstFrameReady`.
                    if !is_active {
                        if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                            slot.handle.set_media_suspended(true);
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
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if let Some(ref deck) = self.scene_deck {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                    } else {
                        slot.handle
                            .set_scene_presentation(SceneSlotPresentation::Parked);
                    }
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(error);
                    self.native_sync_dirty = true;
                    return true;
                }
                self.record_failed_prewarm_item(slot_item_id.to_string());
                false
            }
            WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                    slot.meta.warm_ready = false;
                    slot.is_prewarming = false;
                    slot.handle.set_host_scroll_swipe_enabled(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    if let Some(ref deck) = self.scene_deck {
                        deck.set_slot_presentation(&slot.handle, SceneSlotPresentation::Parked);
                    } else {
                        slot.handle
                            .set_scene_presentation(SceneSlotPresentation::Parked);
                    }
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(reason);
                    self.native_sync_dirty = true;
                    return true;
                }
                self.record_failed_prewarm_item(slot_item_id.to_string());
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
        let prev_active_id = self.active_item_id();
        #[cfg(not(target_os = "macos"))]
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        #[cfg(target_os = "macos")]
        let outgoing: Option<OutgoingSlideSnapshot> = None;
        if self.state.step_next() {
            self.last_swipe_dir = 1;
            self.transition_to_current_slide_with_spring(prev_active_id, outgoing, 1, cx);
        }
    }

    pub fn go_prev_item(&mut self, cx: &mut Context<Self>) {
        let prev_active_id = self.active_item_id();
        #[cfg(not(target_os = "macos"))]
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        #[cfg(target_os = "macos")]
        let outgoing: Option<OutgoingSlideSnapshot> = None;
        if self.state.step_prev() {
            self.last_swipe_dir = -1;
            self.transition_to_current_slide_with_spring(prev_active_id, outgoing, -1, cx);
        }
    }

    /// Processes a wheel-to-swipe gesture over the right Douyin rail or bottom dock (works even
    /// while playing a game in `Explore` mode!).
    pub fn handle_chrome_wheel_swipe(&mut self, delta_y: f32, cx: &mut Context<Self>) -> bool {
        if self.is_stage_occluded() {
            return false;
        }
        let prev_active_id = self.state.active_item().map(|it| it.id);
        #[cfg(not(target_os = "macos"))]
        let outgoing = self.capture_outgoing_slide_snapshot(cx);
        #[cfg(target_os = "macos")]
        let outgoing: Option<OutgoingSlideSnapshot> = None;
        if self.state.handle_wheel_step_with_mode(delta_y, true) {
            let dir = self.state.last_transition_dir;
            self.last_swipe_dir = if dir < 0 { -1 } else { 1 };
            self.transition_to_current_slide_with_spring(prev_active_id, outgoing, dir, cx);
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
    /// updates proactive AOT pre-prepare DPR mode (and `.fworld` internal render scale), and
    /// returns keyboard focus straight back to the active stage.
    pub fn cycle_perf_tier(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.state.perf_tier = self.state.perf_tier.next_cycle();
        self.fworld_engine
            .set_render_scale(scene_perf_tier_to_fworld_scale(self.state.perf_tier));
        if let Some(ref srv) = self.runtime_server {
            srv.set_active_dpr_mode(scene_perf_tier_to_dpr_mode(self.state.perf_tier));
        }
        if !self.is_fworld_active() {
            let js = build_scene_set_dpr_js(self.state.perf_tier.as_dpr_param());
            self.eval_scene_js(&js);
        }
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
        if self.is_fworld_ready() {
            self.fworld_engine.handle_mouse_drag(0.0, 0.0);
            self.sync_fworld_telemetry_to_state();
            self.focus_active_stage_surface(None, cx);
            return;
        }
        self.state.interaction_mode = SceneInteractionMode::Explore;
        self.state.tour_state = TourPlaybackState::Interactive;
        self.state.is_paused = false;
        self.sync_host_scroll_ownership_for_active(cx);
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){if(typeof window.__FABUSHI_SCENE_HOST__.interact==='function'){window.__FABUSHI_SCENE_HOST__.interact();}else{window.__FABUSHI_SCENE_HOST__.command('tour_pause');window.__FABUSHI_SCENE_HOST__.setInteractionMode('explore');}}",
        );
        self.focus_active_stage_surface(None, cx);
    }

    /// Resumes the guided camera tour and returns to swipe-friendly `Browse` mode.
    pub fn resume_tour(&mut self, cx: &mut Context<Self>) {
        if self.is_fworld_ready() {
            self.fworld_engine.resume_tour();
            self.sync_fworld_telemetry_to_state();
            cx.notify();
            return;
        }
        self.state.interaction_mode = SceneInteractionMode::Browse;
        self.state.tour_state = TourPlaybackState::Playing;
        self.state.is_paused = false;
        self.sync_host_scroll_ownership_for_active(cx);
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){window.__FABUSHI_SCENE_HOST__.setInteractionMode('browse');window.__FABUSHI_SCENE_HOST__.command('tour_resume');}",
        );
        cx.notify();
    }

    /// Restarts the guided camera tour from `t = 0`.
    pub fn restart_tour(&mut self, cx: &mut Context<Self>) {
        if self.is_fworld_ready() {
            self.fworld_engine.restart_tour();
            self.sync_fworld_telemetry_to_state();
            cx.notify();
            return;
        }
        self.state.interaction_mode = SceneInteractionMode::Browse;
        self.state.tour_state = TourPlaybackState::Playing;
        self.state.is_paused = false;
        self.sync_host_scroll_ownership_for_active(cx);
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
                slot.handle.set_media_suspended(muted);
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
        if self.is_fworld_ready() {
            if self.fworld_engine.camera().mode() == FWorldCameraMode::AutoTour {
                self.pause_tour_and_interact(cx);
            } else {
                self.resume_tour(cx);
            }
            return;
        }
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
        let mode_str = self.state.interaction_mode.as_str();
        self.sync_host_scroll_ownership_for_active(cx);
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
        let mut mode_changed = false;
        match cmd {
            "toggle_pause" | "tour_toggle" => self.state.is_paused = !self.state.is_paused,
            "replay" | "restart" | "tour_restart" => self.state.is_paused = false,
            "explore" | "interact" => {
                self.state.interaction_mode = SceneInteractionMode::Explore;
                mode_changed = true;
                if self.state.tour_supported {
                    self.state.tour_state = TourPlaybackState::Interactive;
                }
            }
            "browse" => {
                self.state.interaction_mode = SceneInteractionMode::Browse;
                mode_changed = true;
            }
            _ => {}
        }
        if mode_changed {
            self.sync_host_scroll_ownership_for_active(cx);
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
            PublishTargetMode::ExternalSiteBot => {
                let raw_url = self.state.publish_draft.site_url.trim().to_string();
                if raw_url.is_empty() {
                    self.state.publish_draft.error_message = Some(
                        tr_str(
                            &self.language_id,
                            "请输入公开网站域名或 API 地址（例如 https://sarvakosa.com）",
                            "Enter a public website domain or API URL (e.g. https://sarvakosa.com)",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
                self.state.publish_draft.submitting = true;
                self.state.publish_draft.error_message = None;
                cx.emit(ScenesWorkspaceEvent::ConnectExternalSite { url: raw_url });
                cx.notify();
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

    pub fn set_connected_federated_sites(
        &mut self,
        sites: Vec<super::state::ConnectedFederatedSiteSummary>,
        cx: &mut Context<Self>,
    ) {
        self.state.connected_federated_sites = sites;
        cx.notify();
    }

    pub fn finish_external_site_connect(&mut self, cx: &mut Context<Self>) {
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.error_message = None;
        self.state.publish_draft.site_url.clear();
        self.close_publish_modal(cx);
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
            SceneInputField::PublishSiteUrl => Some(&mut self.state.publish_draft.site_url),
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
            if self.is_fworld_ready()
                && self.fworld_engine.camera().mode() != FWorldCameraMode::AutoTour
            {
                self.resume_tour(cx);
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

        // Native `.fworld` engine keyboard controls (WASD/QE/Shift 6DoF flight, B Great-Turn,
        // C ride bullet train, 1..9 bookmarks, T resume tour, R restart, Space pause/resume).
        // In AutoTour mode, plain Up/Down switches slides just like Douyin Browse mode.
        if self.is_fworld_ready() && !self.is_stage_occluded() {
            if !mods.platform && !mods.control && !mods.alt {
                if self.fworld_engine.camera().mode() == FWorldCameraMode::AutoTour {
                    if key == "down" {
                        self.go_next_item(cx);
                        return true;
                    }
                    if key == "up" {
                        self.go_prev_item(cx);
                        return true;
                    }
                }
                if self.fworld_engine.handle_key_down(key, mods.shift) {
                    self.sync_fworld_telemetry_to_state();
                    cx.notify();
                    return true;
                }
            }
            return false;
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

    pub fn handle_key_up_event(&mut self, event: &KeyUpEvent) {
        if self.is_fworld_ready() {
            self.fworld_engine.handle_key_up(event.keystroke.key.as_str());
        }
    }

    // -------------------------------------------------------------------------
    // Server Sync Callbacks
    // -------------------------------------------------------------------------

    pub fn apply_server_scenes(&mut self, scenes: Vec<CodeSceneDto>, cx: &mut Context<Self>) {
        self.failed_prewarm_item_ids.clear();
        self.state.merge_server_scenes(scenes);
        self.sync_feed_sequence_to_runtime();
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
        let is_hosted = active_item.is_some_and(ImmersiveFeedItem::is_hosted_url_plugin);
        let next_prewarm_status = self.next_slot_prewarm_status();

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

        let is_fworld = self.is_fworld_active();

        // Compact real-time GPU HUD telemetry pill:
        // - `.fworld` slides show `⚡ .fworld 原生引擎 · {FPS} FPS` (+ `· MetalFX` on macOS when active)
        // - WebView/WebGL2 slides keep coarse 5-FPS buckets (0 steady-state jitter).
        let telemetry_badge: Option<(u32, String, bool)> = if is_fworld {
            let st = self.fworld_stats();
            let dot_rgb = if !self.is_fworld_ready() {
                0x38BDF8
            } else if st.fps >= 50 || st.fps == 0 {
                0x34D399
            } else if st.fps >= 30 {
                0xFBBF24
            } else {
                0xFB7185
            };
            let label = if self.is_fworld_ready() {
                self.fworld_hud_badge()
            } else {
                tr_str(
                    lang,
                    "⚡ .fworld 原生引擎 · 加载中...",
                    "⚡ .fworld Native Engine · Loading...",
                )
                .to_string()
            };
            Some((dot_rgb, label, true))
        } else if self.state.scene_ready && !is_hosted {
            self.state.displayed_fps().map(|fps| {
                let dot_rgb = if fps >= 50 {
                    0x34D399
                } else if fps >= 35 {
                    0xFBBF24
                } else {
                    0xFB7185
                };
                (dot_rgb, format!("{fps} FPS"), false)
            })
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
                // Right: Live GPU FPS HUD + Prewarm + Counter + Publish
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .when_some(telemetry_badge, |row, (dot_rgb, label, is_native_fworld)| {
                        row.child(
                            div()
                                .id(if is_native_fworld {
                                    "scenes-fworld-engine-pill"
                                } else {
                                    "scenes-governor-telemetry-pill"
                                })
                                .px(px(8.5))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(if is_native_fworld {
                                    rgba(0x38BDF820)
                                } else {
                                    rgba(0xFFFFFF0D)
                                })
                                .border_1()
                                .border_color(if is_native_fworld {
                                    rgba(0x38BDF866)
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
                                        .font_weight(if is_native_fworld {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_native_fworld {
                                            rgb(0xBAE6FD)
                                        } else {
                                            rgb(0xE2E8F0)
                                        })
                                        .child(label),
                                ),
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
        let is_fworld = self.is_fworld_active();
        let fworld_ready = self.is_fworld_ready();
        let fworld_element = if is_fworld && fworld_ready {
            self.fworld_engine.render_gpui_element()
        } else {
            None
        };

        #[cfg(not(target_os = "macos"))]
        let spring_active = !is_fworld && self.swipe_spring.is_active();
        #[cfg(target_os = "macos")]
        let spring_active = false;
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

        let show_native = self.should_display_native_webview();
        let has_ready_url = if is_fworld {
            fworld_ready
        } else {
            self.has_ready_stage_target_for_item(item)
        };
        let active_warm = self.active_slot_is_warm_ready();
        let stage_error = self.state.stage_error.clone();
        #[cfg(target_os = "macos")]
        let deck_handles_cover = self.scene_deck.is_some() && show_native;
        #[cfg(not(target_os = "macos"))]
        let deck_handles_cover = false;
        // On macOS, once `MacSceneDeck` is attached, its opaque hardware `coverLayer` handles
        // cold-boot posters & loading cards seamlessly at `z = 10` — NEVER flashing GPUI's
        // loading overlay on warm swipes or competing with `CAMetalLayer`.
        let show_cover_card = stage_error.is_some()
            || if is_fworld {
                !fworld_ready || fworld_element.is_none()
            } else {
                !deck_handles_cover
                    && (!has_ready_url || (!active_warm && self.state.stage_loading))
            };
        let download_hint = if is_fworld && !fworld_ready {
            let is_streaming_cloud = self
                .active_fworld_slug()
                .is_some_and(|slug| self.fworld_fetching_slugs.contains(&slug));
            Some(
                if is_streaming_cloud {
                    tr_str(
                        &self.language_id,
                        "正在流式加载 .fworld 原生 3D 世界...",
                        "Streaming native .fworld 3D world...",
                    )
                } else {
                    tr_str(
                        &self.language_id,
                        "正在加载 .fworld 原生 3D 世界...",
                        "Loading native .fworld 3D world...",
                    )
                }
                .to_string(),
            )
        } else {
            item.ui_plugin_app_id()
                .and_then(|aid| self.state.plugin_download_status.get(aid))
                .cloned()
        };
        let cover_image = if show_cover_card {
            self.resolve_item_cover_image(item)
        } else {
            None
        };

        #[cfg(target_os = "macos")]
        let freeze_img = if !is_fworld && self.is_stage_occluded() {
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
                            let w = f32::from(bounds.size.width);
                            let h = f32::from(bounds.size.height);
                            if w.is_finite() && h.is_finite() && w > 64.0 && h > 40.0 {
                                entity_for_height.update(cx, |this, _| {
                                    this.latest_stage_height_px = h;
                                    this.fworld_stage_size_px =
                                        ((w.round() as u32).clamp(160, 1920), (h.round() as u32).clamp(90, 1080));
                                });
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .when(is_fworld, |el| {
                el.child(
                    div()
                        .id("scenes-fworld-native-viewport")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .overflow_hidden()
                        .cursor_grab()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                if this.is_stage_occluded() {
                                    return;
                                }
                                this.focus_handle.focus(window);
                                this.pending_focus_claim = false;
                                this.fworld_dragging = true;
                                this.fworld_last_mouse_pos = Some(ev.position);
                                cx.notify();
                            }),
                        )
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                            if !this.fworld_dragging {
                                return;
                            }
                            if ev.pressed_button != Some(MouseButton::Left) {
                                this.fworld_dragging = false;
                                this.fworld_last_mouse_pos = None;
                                return;
                            }
                            if let Some(prev) = this.fworld_last_mouse_pos {
                                let dx = f32::from(ev.position.x) - f32::from(prev.x);
                                let dy = f32::from(ev.position.y) - f32::from(prev.y);
                                this.fworld_last_mouse_pos = Some(ev.position);
                                if dx.abs() > 0.01 || dy.abs() > 0.01 {
                                    this.fworld_engine.handle_mouse_drag(dx, dy);
                                    this.sync_fworld_telemetry_to_state();
                                    cx.notify();
                                }
                            } else {
                                this.fworld_last_mouse_pos = Some(ev.position);
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| {
                                this.fworld_dragging = false;
                                this.fworld_last_mouse_pos = None;
                            }),
                        )
                        .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                            if this.is_stage_occluded() || !this.is_fworld_ready() {
                                return;
                            }
                            if this.fworld_engine.camera().mode() != FWorldCameraMode::AutoTour {
                                let dy = match ev.delta {
                                    ScrollDelta::Pixels(pt) => f32::from(pt.y),
                                    ScrollDelta::Lines(pt) => pt.y * 28.0,
                                };
                                this.fworld_engine.handle_scroll_zoom(dy);
                                this.sync_fworld_telemetry_to_state();
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .when_some(fworld_element, |vp, elem| vp.child(elem)),
                )
            })
            .when(
                !is_fworld && cfg!(not(target_os = "macos")) && stage_error.is_none(),
                |el| {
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
                },
            )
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
                                    let scale = window.scale_factor().clamp(1.0, 3.0);
                                    let should_defer = entity_for_canvas.update(cx, |this, _| {
                                        let w = f32::from(bounds.size.width);
                                        let h = f32::from(bounds.size.height);
                                        if w.is_finite() && h.is_finite() && w > 64.0 && h > 40.0 {
                                            this.latest_stage_height_px = h;
                                            this.fworld_stage_size_px = (
                                                ((w * scale).round() as u32).clamp(160, 3840),
                                                ((h * scale).round() as u32).clamp(90, 2160),
                                            );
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

    /// Builds the full production `ScenesWorkspace` GPUI element tree (top progress hairline,
    /// slim top bar / cinema strip, live or polymorphic stage, bottom Douyin caption bar, right
    /// Douyin rail, and active drawers/modals). Called verbatim by `Render::render()`.
    pub fn render_workspace_tree(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let visible_arc = self.state.visible_items_arc();
        let visible_count = visible_arc.len();
        let active_idx = if visible_count == 0 {
            0
        } else {
            self.state.active_index.min(visible_count - 1)
        };
        let active_item = visible_arc.get(active_idx);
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
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, _| {
                this.handle_key_up_event(ev);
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
                self.render_cinema_exit_strip(active_item, visible_count, active_idx, cx)
            } else {
                self.render_slim_top_bar(active_item, visible_count, cx)
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .map(|row| {
                        let Some(item) = active_item else {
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
                active_item.filter(|_| self.state.caption_expanded),
                |root, item| root.child(render_expanded_caption_sheet(self, item, cx)),
            )
            .when_some(
                active_item.filter(|_| self.state.comments_drawer_open),
                |root, item| root.child(render_comments_drawer(self, item, cx)),
            )
            .when(self.state.publish_modal_open, |root| {
                root.child(render_publish_scene_modal(self, &self.palette, cx))
            })
            .into_any_element()
    }
}

impl Render for ScenesWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Display-vsync swipe spring pacing on Linux/Windows CEF (`SP-F10`):
        // strictly called inside `Render::render()` via `window.request_animation_frame()`,
        // settling cleanly to 0-FPS idle once finished.
        #[cfg(not(target_os = "macos"))]
        if !is_headless_test_env() && self.swipe_spring.is_active() {
            if self.swipe_spring.sample_at(Instant::now()) {
                window.request_animation_frame();
            } else {
                self.outgoing_slide_snapshot = None;
                self.mark_native_sync_dirty();
            }
        }

        // Display-vsync `.fworld` frame pacing (`SP-F10`) replacing fixed 8ms timer threads:
        if !self.is_stage_occluded() && self.is_fworld_ready() && !is_headless_test_env() {
            if !self.fworld_loop_running {
                self.ensure_fworld_loop_running(cx);
            }
            if self.fworld_loop_running {
                let tick_start = Instant::now();
                let dt_secs = self
                    .fworld_last_tick_at
                    .map(|prev| tick_start.saturating_duration_since(prev).as_secs_f32())
                    .unwrap_or(1.0 / 60.0)
                    .clamp(0.001, 0.05);
                self.fworld_last_tick_at = Some(tick_start);
                let (w, h) = self.fworld_stage_size_px;
                if self.fworld_engine.tick_and_render(w, h, dt_secs) {
                    self.sync_fworld_telemetry_to_state();
                }
                window.request_animation_frame();
            }
        } else if self.fworld_loop_running {
            self.stop_fworld_loop();
        }

        if self.pending_focus_claim
            && !self.is_stage_occluded()
            && self.state.active_input == SceneInputField::None
            && self.state.stage_error.is_none()
        {
            if self.is_fworld_active() {
                if !self.focus_handle.is_focused(window) {
                    self.focus_handle.focus(window);
                }
                self.pending_focus_claim = false;
            } else {
                #[cfg(not(target_os = "macos"))]
                if let Some(ref surf) = self.cef_surface {
                    let fh = surf.read(cx).focus_handle(cx);
                    if !fh.is_focused(window) {
                        fh.focus(window);
                    }
                    self.pending_focus_claim = false;
                }
            }
        }

        self.render_workspace_tree(cx)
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
