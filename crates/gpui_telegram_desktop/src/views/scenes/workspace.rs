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
use std::sync::Arc;

use bot_browser::engine::CefEngineHost;
#[cfg(not(target_os = "macos"))]
use bot_browser::engine::{EngineStatus, OpenTabOptions};
use fabushi_harness::scenes::{
    DynamicSceneRegistration, LocalSceneRuntimeServer, SceneBridgeEvent, SceneBridgeEventKind,
    SceneInteractionMode,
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
use crate::components::bots::{EmbeddedWkWebView, WkWebViewConfig, WkWebViewEvent};
use crate::components::ui::{pop_last_char, sanitize_paste_text};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::browser::engine_surface::CefEngineSurface;
use crate::views::browser::workspace::resolve_browser_tokio_handle;

use super::pool::{
    LiveStagePool, MAX_LIVE_POOL_SLOTS, PooledSlotMeta, SCENE_FOCUS_JS, SCENE_RELEASE_WEBGL_JS,
    SCENE_SUSPEND_JS, append_loopback_runtime_params, build_scene_resume_and_focus_js,
    build_scene_set_dpr_js, build_scene_set_muted_js,
};
use super::render_overlays::{
    format_scene_count, render_comments_drawer, render_immersive_author_avatar,
    render_publish_scene_modal,
};
use super::render_stage::{
    render_code_scene_status_overlay, render_douyin_bottom_caption_bar, render_empty_stage,
    render_expanded_caption_sheet, render_polymorphic_gpui_stage, resolve_stage_image_source,
};
use super::state::{
    ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload,
    MAX_CONCURRENT_CLOUD_PREFETCHES, PublishTargetMode, SceneInputField, ScenesWorkspaceState,
    TourPlaybackState,
};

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
    runtime_server: Option<Arc<LocalSceneRuntimeServer>>,
    runtime_server_starting: bool,
    loaded_stage_url: String,
    pending_focus_claim: bool,
    cover_image_cache: RefCell<HashMap<String, Option<Arc<RenderImage>>>>,
    fetching_cover_ids: HashSet<String>,
    #[cfg(target_os = "macos")]
    wk_pool: LiveStagePool<EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    wkwebview_freeze_image: Option<Arc<RenderImage>>,
    #[cfg(not(target_os = "macos"))]
    cef_host: Option<Arc<CefEngineHost>>,
    cef_surface: Option<Entity<CefEngineSurface>>,
    #[cfg(not(target_os = "macos"))]
    cef_pool: LiveStagePool<u64>,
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
            runtime_server: None,
            runtime_server_starting: false,
            loaded_stage_url: String::new(),
            pending_focus_claim: true,
            cover_image_cache: RefCell::new(HashMap::new()),
            fetching_cover_ids: HashSet::new(),
            #[cfg(target_os = "macos")]
            wk_pool: LiveStagePool::new(MAX_LIVE_POOL_SLOTS),
            #[cfg(target_os = "macos")]
            wkwebview_freeze_image: None,
            #[cfg(not(target_os = "macos"))]
            cef_host,
            cef_surface: None,
            #[cfg(not(target_os = "macos"))]
            cef_pool: LiveStagePool::new(MAX_LIVE_POOL_SLOTS),
        };
        ws.ensure_runtime_server_started(cx);
        ws
    }

    /// Attaches the Desktop `.fapp` host so `LocalSceneRuntimeServer` serves verified multi-file
    /// `.fapp` packages and `fabushi.host.v1` JSON-RPCs directly on loopback (macOS + Linux/Windows).
    pub fn set_fapp_host(&mut self, host: Arc<DesktopFappHost>, cx: &mut Context<Self>) {
        if let Some(ref srv) = self.runtime_server {
            srv.set_fapp_host(host.installer_arc(), Some(host.rpc_handler()));
        }
        self.fapp_host = Some(host);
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

    /// Returns `true` on macOS when an unoccluded live `WKWebView` inside Swipe Feed should retain
    /// AppKit `NSWindow.firstResponder` so arrow keys, WASD, and Space drive the game directly.
    pub fn should_native_webview_own_keyboard(&self) -> bool {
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
                self.wk_pool
                    .get(&item.id)
                    .is_some_and(|slot| !slot.handle.is_hidden())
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
    /// - Linux/Windows live game/scene: `CefEngineSurface`'s focus handle (zero-click gameplay!)
    /// - Modals/drawers/loading/macOS GPUI fallback: `ScenesWorkspace`'s own focus handle.
    pub fn preferred_focus_handle(&self, cx: &App) -> FocusHandle {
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
        #[cfg(target_os = "macos")]
        {
            let _ = window;
            if let Some(active) = self.state.active_item() {
                if let Some(slot) = self.wk_pool.get(&active.id) {
                    if !slot.handle.is_hidden() {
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
            self.sync_active_stage(cx);
        } else {
            // A background neighbor (`N+1`/`N+2`/`N+3`) finished zero-disk RAM mounting:
            // immediately pre-warm `N+1` in the live WebView/CEF pool (`?preload=1&muted=1`)
            // and keep the concurrent cloud lookahead pipeline full!
            self.prewarm_neighbor_cef_if_applicable(cx);
            self.schedule_background_cloud_prefetches(cx);
        }
        cx.notify();
    }

    pub fn on_plugin_installed(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.state.mark_plugin_installed(app_id);
        let active_item = self.state.active_item();
        let is_active = active_item
            .as_ref()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
            .unwrap_or(false);
        if is_active {
            if let Some(ref item) = active_item {
                #[cfg(target_os = "macos")]
                if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
                    slot.meta.url.clear();
                }
                #[cfg(not(target_os = "macos"))]
                if let Some(slot) = self.cef_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
                    slot.meta.url.clear();
                }
            }
            self.state.stage_error = None;
            self.loaded_stage_url.clear();
            self.pending_focus_claim = true;
            self.sync_active_stage(cx);
        } else {
            // A background neighbor (`N+1`/`N+2`/`N+3`) finished downloading & unpacking into
            // `~/.fabushi/apps/`: immediately pre-warm `N+1` in the live WebView/CEF pool
            // (`?preload=1&muted=1`) and keep the concurrent cloud lookahead pipeline full!
            self.prewarm_neighbor_cef_if_applicable(cx);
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

    /// Receives an asynchronously fetched and off-thread-decoded cloud cover thumbnail from
    /// `/api/v1/fabushi/apps/packages/{app_id}/cover`.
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
        let _ = self.state.focus_by_id_or_app_id(app_id);
        self.loaded_stage_url.clear();
        self.pending_focus_claim = true;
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

    fn next_slot_is_warm_ready(&self) -> bool {
        let (_, Some(next)) = self.state.neighbor_items() else {
            return false;
        };
        #[cfg(target_os = "macos")]
        {
            self.wk_pool.is_warm_ready(&next.id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.cef_pool.is_warm_ready(&next.id)
        }
    }

    fn should_display_native_webview(&self) -> bool {
        !self.is_stage_occluded()
            && self.state.stage_error.is_none()
            && self.active_stage_target().is_some()
    }

    fn hide_all_wk_pool_slots(&mut self) {
        #[cfg(target_os = "macos")]
        for slot in self.wk_pool.iter_mut() {
            slot.handle.set_allow_first_responder(false);
            slot.handle.set_media_suspended(true);
            slot.handle.set_hidden(true);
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
        self.apply_native_occlusion_transition(was_occluded, now_occluded, popover_passthrough);
        cx.notify();
    }

    fn apply_native_occlusion_transition(
        &mut self,
        was_occluded: bool,
        now_occluded: bool,
        popover_passthrough: bool,
    ) {
        #[cfg(target_os = "macos")]
        {
            let active_id = self.state.active_item().map(|it| it.id);
            let show_active = !now_occluded
                && self.state.stage_error.is_none()
                && self.active_stage_target().is_some()
                && self.active_slot_is_warm_ready();
            for slot in self.wk_pool.iter_mut() {
                let is_active = active_id.as_deref() == Some(slot.meta.item_id.as_str());
                if now_occluded {
                    if is_active && !was_occluded && !slot.handle.is_hidden() {
                        let _ = slot.handle.request_bgra_snapshot();
                    }
                    slot.handle.set_popover_passthrough(popover_passthrough);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_hidden(true);
                } else if is_active && show_active {
                    slot.handle.set_popover_passthrough(false);
                    slot.handle.set_hidden(false);
                    slot.handle.set_media_suspended(self.state.is_muted);
                    if self.state.active_input == SceneInputField::None {
                        slot.handle.claim_first_responder();
                    }
                } else {
                    slot.handle.set_popover_passthrough(false);
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_hidden(true);
                }
            }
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
                    slot.handle.set_allow_first_responder(false);
                    slot.handle.set_media_suspended(true);
                    slot.handle.set_hidden(true);
                }
            }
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
                        host.sleep_pooled_tab(slot.handle);
                    }
                }
            }
        }
    }

    pub fn hide_native_surfaces(&mut self, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        #[cfg(target_os = "macos")]
        {
            for slot in self.wk_pool.iter_mut() {
                slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                slot.meta.preloaded_paused = true;
                slot.handle.set_allow_first_responder(false);
                slot.handle.set_media_suspended(true);
                slot.handle.set_hidden(true);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(host) = self.cef_host.clone() {
                for slot in self.cef_pool.iter_mut() {
                    Self::eval_js_on_cef_tab(Arc::clone(&host), slot.handle, SCENE_SUSPEND_JS);
                    slot.meta.preloaded_paused = true;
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
        let resume_js = build_scene_resume_and_focus_js(
            self.state.is_muted,
            self.state.perf_tier.as_dpr_param(),
        );
        #[cfg(target_os = "macos")]
        if let Some(active) = self.state.active_item() {
            if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                slot.meta.preloaded_paused = false;
                slot.handle.set_media_suspended(self.state.is_muted);
                slot.handle.evaluate_js(&resume_js);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.eval_scene_js(&resume_js);
        }
        self.sync_active_stage(cx);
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
                    }
                    // Flush all bundles that arrived while the server was starting (zero drops!).
                    for (scene_id, entry) in this.state.drain_pending_dynamic_bundles() {
                        server_arc.register_dynamic_scene(entry);
                        this.state.hydrated_bundle_ids.insert(scene_id);
                    }
                    this.runtime_server = Some(Arc::clone(&server_arc));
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
    ///   and immediately suspend at ~0% CPU/GPU without ever mutating the active slide's HUD.
    /// - Late events from outgoing slides are dropped cleanly (zero cross-slide contamination).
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

        // Background pre-warm slot completion (`FirstFrameReady` / `Ready` for a non-active slide).
        if !matches_active {
            if matches!(
                ev.kind,
                SceneBridgeEventKind::FirstFrameReady | SceneBridgeEventKind::Ready
            ) {
                let mut marked_any = false;
                #[cfg(target_os = "macos")]
                if let Some(marked_id) = self.wk_pool.mark_warm_ready_by_slug(&ev_slug) {
                    if let Some(slot) = self.wk_pool.get_mut(&marked_id) {
                        slot.meta.preloaded_paused = true;
                        slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                        slot.handle.set_media_suspended(true);
                        slot.handle.set_hidden(true);
                    }
                    marked_any = true;
                }
                #[cfg(not(target_os = "macos"))]
                if let Some(marked_id) = self.cef_pool.mark_warm_ready_by_slug(&ev_slug) {
                    if let Some(slot) = self.cef_pool.get_mut(&marked_id) {
                        slot.meta.preloaded_paused = true;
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

        if let Some(fps) = ev.fps.filter(|&v| v > 0) {
            self.state.live_fps = Some(fps);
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
                    self.go_next_item(cx);
                }
            }
            SceneBridgeEventKind::SwipePrev => {
                if !self.is_stage_occluded() {
                    self.go_prev_item(cx);
                }
            }
            SceneBridgeEventKind::FirstFrameReady | SceneBridgeEventKind::Ready => {
                let mut was_preloaded_paused = false;
                if let Some(ref item) = active_item {
                    #[cfg(target_os = "macos")]
                    if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                        was_preloaded_paused = slot.meta.preloaded_paused;
                        slot.meta.warm_ready = true;
                        slot.meta.preloaded_paused = false;
                    }
                    #[cfg(not(target_os = "macos"))]
                    if let Some(slot) = self.cef_pool.get_mut(&item.id) {
                        was_preloaded_paused = slot.meta.preloaded_paused;
                        slot.meta.warm_ready = true;
                        slot.meta.preloaded_paused = false;
                    }
                }
                self.state.scene_ready = true;
                self.state.stage_loading = false;
                self.pending_focus_claim = true;
                let post_ready_js = if was_preloaded_paused {
                    Some(build_scene_resume_and_focus_js(
                        self.state.is_muted,
                        self.state.perf_tier.as_dpr_param(),
                    ))
                } else {
                    None
                };
                if let Some(ref js) = post_ready_js {
                    self.eval_scene_js(js);
                } else if self.state.is_muted {
                    self.eval_scene_js(&build_scene_set_muted_js(true));
                }
                #[cfg(target_os = "macos")]
                if !self.is_stage_occluded() && self.state.active_input == SceneInputField::None {
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                            slot.handle.set_hidden(false);
                            slot.handle.set_media_suspended(self.state.is_muted);
                            slot.handle.claim_first_responder();
                            if post_ready_js.is_none() {
                                slot.handle.evaluate_js(SCENE_FOCUS_JS);
                            }
                            self.pending_focus_claim = false;
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    if post_ready_js.is_none() {
                        self.eval_scene_js(SCENE_FOCUS_JS);
                    }
                    self.prewarm_neighbor_cef_if_applicable(cx);
                }
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                if !self.state.is_active_passive_cinema() {
                    self.state.interaction_mode = SceneInteractionMode::parse_str(&ev.detail);
                }
                #[cfg(target_os = "macos")]
                if !self.is_stage_occluded() && self.state.active_input == SceneInputField::None {
                    if let Some(ref item) = active_item {
                        if let Some(slot) = self.wk_pool.get(&item.id) {
                            if !slot.handle.is_hidden() {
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
                cx.notify();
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
                            if !slot.handle.is_hidden() {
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

    fn is_fapp_installed_locally(&self, app_id: &str) -> bool {
        self.fapp_host
            .as_ref()
            .is_some_and(|h| h.get_installed(app_id).is_some())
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

    fn resolve_item_cover_image(&self, item: &ImmersiveFeedItem) -> Option<ImageSource> {
        if let Some(cached) = self.cover_image_cache.borrow().get(&item.id) {
            return cached.clone().map(ImageSource::Render);
        }
        // 1. For `.fapp` plugins: resolve directly from verified local `~/.fabushi/apps/` asset
        //    when installed; otherwise wait cleanly for the async RAM-cached cloud cover fetch
        //    (`/api/v1/fabushi/apps/packages/{app_id}/cover`) while rendering the genre shimmer card.
        if let (Some(aid), Some(cover_rel)) = (item.ui_plugin_app_id(), item.cover_asset()) {
            let lower = cover_rel.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("data:image/")
                || lower.starts_with("file://")
            {
                return resolve_stage_image_source(cover_rel);
            }
            if let Some(ref host) = self.fapp_host {
                let installer = host.installer_arc();
                let clean_rel = cover_rel.trim().trim_start_matches('/');
                let asset = installer
                    .resolve_verified_asset_arc(aid, clean_rel)
                    .or_else(|_| {
                        if !clean_rel.starts_with("ui/web/") {
                            installer
                                .resolve_verified_asset_arc(aid, &format!("ui/web/{clean_rel}"))
                        } else {
                            Err(fabushi_harness::apps::InstallerError::AssetNotFound {
                                app_id: aid.to_string(),
                                rel_path: clean_rel.to_string(),
                            })
                        }
                    })
                    .ok();
                if let Some(verified) = asset {
                    let decoded = decode_image_bytes_to_render_image(&verified.bytes);
                    self.insert_cover_cache_entry(&item.id, decoded.clone());
                    return decoded.map(ImageSource::Render);
                }
            }
            return None;
        }
        // 2. Fallback for CodeScene / Game URL covers.
        item.cover_asset().and_then(resolve_stage_image_source)
    }

    /// Prefetches lightweight (~15 KB) RAM-cached cover thumbnails for `N`, `N+1`, and `N+2`
    /// over the network so rapid flicking shows crisp cover artwork immediately.
    fn schedule_cover_prefetches(&mut self, cx: &mut Context<Self>) {
        for (item_id, app_id) in self.state.cover_prefetch_targets(2) {
            if self.cover_image_cache.borrow().contains_key(&item_id)
                || self.fetching_cover_ids.contains(&item_id)
                || self.is_fapp_installed_locally(&app_id)
            {
                continue;
            }
            self.fetching_cover_ids.insert(item_id.clone());
            cx.emit(ScenesWorkspaceEvent::FetchPluginCover { item_id, app_id });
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
                    && !self.is_fapp_ram_mounted(&app_id)
                    && self.runtime_server.is_some()
                {
                    if self.state.downloading_plugin_ids.insert(app_id.clone()) {
                        if !self.is_fapp_ready_for_loopback(&app_id) {
                            self.state.stage_loading = true;
                            self.state.stage_error = None;
                        }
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

        // Prefetch lightweight remote covers (`N`, `N+1`, `N+2`) and up to 3 concurrent cloud
        // zero-disk RAM streams (`N+1` highest priority, `N+2`, `N+3`) so swipes are instant (<16ms).
        self.schedule_cover_prefetches(cx);
        self.schedule_background_cloud_prefetches(cx);
    }

    /// Unified slide transition handler: suspends outgoing slide, promotes an already-warm pooled
    /// slot in `<16ms` (or shows instant cover + shimmer while booting cold), and kicks off hydration.
    fn transition_to_current_slide(&mut self, cx: &mut Context<Self>) {
        self.suspend_non_active_slots();
        self.pending_focus_claim = true;
        #[cfg(target_os = "macos")]
        {
            self.wkwebview_freeze_image = None;
        }
        if let Some(active) = self.state.active_item() {
            let resume_js = build_scene_resume_and_focus_js(
                self.state.is_muted,
                self.state.perf_tier.as_dpr_param(),
            );
            #[cfg(target_os = "macos")]
            {
                let occluded = self.is_stage_occluded();
                let is_muted = self.state.is_muted;
                if let Some(slot) = self.wk_pool.get_mut(&active.id) {
                    let is_warm = slot.meta.warm_ready;
                    self.loaded_stage_url = slot.meta.url.clone();
                    if is_warm {
                        slot.meta.preloaded_paused = false;
                        self.state.scene_ready = true;
                        self.state.stage_loading = false;
                        self.state.stage_error = None;
                        slot.handle.evaluate_js(&resume_js);
                        if !occluded {
                            slot.handle.set_hidden(false);
                            slot.handle.set_media_suspended(is_muted);
                            slot.handle.claim_first_responder();
                            self.pending_focus_claim = false;
                        } else {
                            slot.handle.set_media_suspended(true);
                        }
                        self.wk_pool.touch(&active.id);
                        self.request_active_item_hydration(cx);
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
                    self.state.scene_ready = true;
                    self.state.stage_loading = false;
                    self.state.stage_error = None;
                    self.cef_pool.touch(&active.id);
                    self.activate_cef_pool_tab(active_tid, true, Some(&resume_js), cx);
                    self.request_active_item_hydration(cx);
                    self.prewarm_neighbor_cef_if_applicable(cx);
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
            // WebViews hidden so GPUI renders the Instant Cover + Shimmer Loading Card cleanly.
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
            if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                if canonical_stage_route_key(&slot.meta.url) != target_route {
                    slot.meta.warm_ready = false;
                    slot.meta.preloaded_paused = false;
                    slot.meta.url = target_url.clone();
                    self.state.scene_ready = false;
                    self.state.stage_loading = true;
                    slot.handle.set_hidden(true);
                    if !slot.handle.force_load_url(&target_url) {
                        self.loaded_stage_url.clear();
                        self.state.stage_loading = false;
                        self.state.stage_error =
                            Some("WKWebView rejected runtime URL".to_string());
                    }
                }
            }
            // Attachment & pool pre-warm run inside `sync_native_wkwebview` with the active Window.
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.sync_cef_pool_for_active(&item, &target_url, matches!(target, ActiveStageTarget::HostedWeb { .. }), cx);
        }
    }

    /// Reloads the active live stage cleanly (using `force_load_url` on macOS so identical-URL
    /// reloads never fail with a false rejection).
    pub fn reload_active_stage(&mut self, cx: &mut Context<Self>) {
        self.state.bump_slide_gen();
        self.state.stage_error = None;
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.loaded_stage_url.clear();
        self.pending_focus_claim = true;

        if let Some(item) = self.state.active_item() {
            #[cfg(target_os = "macos")]
            if let Some(slot) = self.wk_pool.get_mut(&item.id) {
                slot.meta.warm_ready = false;
                slot.meta.url.clear();
                slot.handle.set_hidden(true);
            }
            #[cfg(not(target_os = "macos"))]
            {
                if let Some(slot) = self.cef_pool.get_mut(&item.id) {
                    slot.meta.warm_ready = false;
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
                let _ = host.navigate(tid, url, false);
                (tid, is_hosted, None)
            } else {
                let warm = slot.meta.warm_ready || is_hosted;
                let resume = if warm && slot.meta.preloaded_paused {
                    slot.meta.preloaded_paused = false;
                    Some(build_scene_resume_and_focus_js(
                        self.state.is_muted,
                        self.state.perf_tier.as_dpr_param(),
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
            self.prewarm_neighbor_cef_if_applicable(cx);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn prewarm_neighbor_cef_if_applicable(&mut self, _cx: &mut Context<Self>) {
        if is_headless_test_env() || !self.active_slot_is_warm_ready() {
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
    // macOS Native WKWebView 3-Slot Live Recycler Pool
    // -------------------------------------------------------------------------

    #[cfg(target_os = "macos")]
    fn attach_wk_pool_slot(
        &mut self,
        window: &Window,
        item: &ImmersiveFeedItem,
        target: &ActiveStageTarget,
        bounds: Bounds<Pixels>,
        preload: bool,
        keep_refs: &[&str],
        cx: &mut Context<Self>,
    ) -> bool {
        let (cfg, url, is_hosted) = match target {
            ActiveStageTarget::Loopback(u) => (
                WkWebViewConfig::scene_loopback_pooled(),
                u.clone(),
                false,
            ),
            ActiveStageTarget::HostedWeb {
                app_id,
                url,
                origin,
            } => (
                WkWebViewConfig::hosted_web_isolated(
                    app_id.as_str(),
                    None,
                    vec![origin.clone()],
                    false,
                ),
                url.clone(),
                true,
            ),
        };
        let Some((mut wv, mut wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg)
        else {
            return false;
        };
        wv.set_auto_claim_on_click(true);
        // Size frame while hidden so WebKit lays out the viewport & compiles WebGL shaders cleanly,
        // then apply media suspension AFTER sync_bounds so visibility hooks never unmute a muted slide.
        wv.sync_bounds(bounds, false);
        wv.set_media_suspended(preload || self.state.is_muted);
        let ok = wv.force_load_url(&url);
        if !ok {
            wv.destroy();
            return false;
        }
        let slot_item_id = item.id.clone();
        let meta = PooledSlotMeta {
            item_id: slot_item_id.clone(),
            slug: item.stage_slug(),
            url,
            is_hosted,
            warm_ready: false,
            preloaded_paused: preload,
            last_used_seq: 0,
        };
        for mut evicted in self.wk_pool.upsert_and_evict_outside(meta, wv, keep_refs) {
            evicted.handle.evaluate_js(SCENE_RELEASE_WEBGL_JS);
            evicted.handle.set_allow_first_responder(false);
            evicted.handle.set_media_suspended(true);
            evicted.handle.set_hidden(true);
            evicted.handle.destroy();
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while wakeup_rx.recv().await.is_some() {
                let alive = weak
                    .update(app, |this, cx| {
                        let (events, snap_opt) =
                            if let Some(slot) = this.wk_pool.get(&slot_item_id) {
                                (
                                    slot.handle.drain_webview_events(),
                                    slot.handle.take_pending_bgra_snapshot(),
                                )
                            } else {
                                return false;
                            };
                        let is_active = this
                            .state
                            .active_item()
                            .is_some_and(|it| it.id == slot_item_id);
                        for ev in events {
                            this.handle_wkwebview_slot_event(&slot_item_id, is_active, ev);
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
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        true
    }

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

        // 1. Evict any slots outside `[prev, active, next]` and release WebGL VRAM immediately.
        for mut evicted in self.wk_pool.evict_outside(&keep_refs) {
            evicted.handle.evaluate_js(SCENE_RELEASE_WEBGL_JS);
            evicted.handle.set_allow_first_responder(false);
            evicted.handle.set_media_suspended(true);
            evicted.handle.set_hidden(true);
            evicted.handle.destroy();
        }

        let popover_passthrough = self.popover_passthrough;
        let active_id_ref = active_item.as_ref().map(|a| a.id.as_str());

        // 2. Keep all non-active pooled slots strictly hidden & audio-suspended.
        for slot in self.wk_pool.iter_mut() {
            if active_id_ref != Some(slot.meta.item_id.as_str()) {
                slot.handle.set_allow_first_responder(false);
                slot.handle.sync_bounds(bounds, false);
                slot.handle.set_media_suspended(true);
            }
        }

        let (Some(active), Some(target)) = (active_item, if show_native { self.active_stage_target() } else { None }) else {
            self.hide_all_wk_pool_slots();
            return;
        };

        let target_url = match &target {
            ActiveStageTarget::Loopback(u) => u.clone(),
            ActiveStageTarget::HostedWeb { url, .. } => url.clone(),
        };
        let target_route = canonical_stage_route_key(&target_url);

        // 3. Ensure active slide has a mounted slot in `wk_pool`.
        if !self.wk_pool.contains_item(&active.id) {
            if !self.attach_wk_pool_slot(window, &active, &target, bounds, false, &keep_refs, cx) {
                self.state.stage_loading = false;
                self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
                return;
            }
            self.loaded_stage_url = target_url.clone();
            self.state.stage_loading = true;
            self.state.stage_error = None;
        }

        let mut load_failed = false;
        let mut active_is_warm = false;
        if let Some(slot) = self.wk_pool.get_mut(&active.id) {
            if canonical_stage_route_key(&slot.meta.url) != target_route {
                slot.meta.warm_ready = false;
                slot.meta.preloaded_paused = false;
                if slot.handle.force_load_url(&target_url) {
                    slot.meta.url = target_url.clone();
                    self.loaded_stage_url = target_url;
                    self.state.scene_ready = false;
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                } else {
                    load_failed = true;
                }
            } else if slot.meta.preloaded_paused && slot.meta.warm_ready {
                slot.meta.preloaded_paused = false;
                let resume_js = build_scene_resume_and_focus_js(
                    self.state.is_muted,
                    self.state.perf_tier.as_dpr_param(),
                );
                slot.handle.evaluate_js(&resume_js);
            }

            active_is_warm = slot.meta.warm_ready || self.state.scene_ready;
            let visible_now = !load_failed && active_is_warm;
            slot.handle.set_popover_passthrough(popover_passthrough);
            slot.handle.sync_bounds(bounds, visible_now);
            slot.handle
                .set_media_suspended(!visible_now || self.state.is_muted);
            let allow_fr = visible_now
                && !popover_passthrough
                && self.state.active_input == SceneInputField::None;
            slot.handle.set_allow_first_responder(allow_fr);
            if allow_fr && self.pending_focus_claim {
                slot.handle.claim_first_responder();
                slot.handle.evaluate_js(SCENE_FOCUS_JS);
                self.pending_focus_claim = false;
            }
        }
        self.wk_pool.touch(&active.id);

        if load_failed {
            self.state.stage_loading = false;
            self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
            return;
        }

        // 4. Once active slide is warm, silently pre-warm `N+1` in the background (`?preload=1&muted=1`)
        //    so swiping to the next game/3D world is an instant <16ms swap!
        if active_is_warm {
            if let Some(ref next) = next_item {
                if !self.wk_pool.contains_item(&next.id) {
                    if let Some(next_target @ ActiveStageTarget::Loopback(_)) =
                        self.resolve_stage_target_for_item(next, true)
                    {
                        let _ = self.attach_wk_pool_slot(
                            window,
                            next,
                            &next_target,
                            bounds,
                            true,
                            &keep_refs,
                            cx,
                        );
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn handle_wkwebview_slot_event(
        &mut self,
        slot_item_id: &str,
        is_active: bool,
        ev: WkWebViewEvent,
    ) {
        match ev {
            WkWebViewEvent::LoadingChanged { is_loading } => {
                if !is_loading {
                    let resume_js = build_scene_resume_and_focus_js(
                        self.state.is_muted,
                        self.state.perf_tier.as_dpr_param(),
                    );
                    if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                        slot.meta.warm_ready = true;
                        if !is_active {
                            slot.meta.preloaded_paused = true;
                            slot.handle.evaluate_js(SCENE_SUSPEND_JS);
                            slot.handle.set_hidden(true);
                            slot.handle.set_media_suspended(true);
                        } else if slot.meta.preloaded_paused {
                            slot.meta.preloaded_paused = false;
                            slot.handle.evaluate_js(&resume_js);
                        }
                    }
                    if is_active {
                        self.state.scene_ready = true;
                        self.state.stage_loading = false;
                        self.pending_focus_claim = true;
                    }
                } else if is_active && !self.active_slot_is_warm_ready() {
                    self.state.stage_loading = true;
                }
            }
            WkWebViewEvent::NavigationFailed { error, .. } => {
                if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                    slot.handle.set_hidden(true);
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(error);
                }
            }
            WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                if let Some(slot) = self.wk_pool.get_mut(slot_item_id) {
                    slot.meta.warm_ready = false;
                    slot.handle.set_hidden(true);
                }
                if is_active {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some(reason);
                }
            }
            _ => {}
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
        self.suspend_active_scene_media();
        if self.state.step_next() {
            self.transition_to_current_slide(cx);
        }
    }

    pub fn go_prev_item(&mut self, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        if self.state.step_prev() {
            self.transition_to_current_slide(cx);
        }
    }

    /// Processes a wheel-to-swipe gesture over the right Douyin rail or bottom dock (works even
    /// while playing a game in `Explore` mode!).
    pub fn handle_chrome_wheel_swipe(&mut self, delta_y: f32, cx: &mut Context<Self>) -> bool {
        if self.is_stage_occluded() {
            return false;
        }
        if self.state.handle_wheel_step_with_mode(delta_y, true) {
            self.transition_to_current_slide(cx);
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

    /// Cycles adaptive WebGL DPR performance tier (`Auto 1.5x -> Turbo 1x -> Crisp 2x`) live and
    /// returns keyboard focus straight back to the game.
    pub fn cycle_perf_tier(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.state.perf_tier = self.state.perf_tier.next_cycle();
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
        let next_warm = self.next_slot_is_warm_ready();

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
                // Right: Next-up pre-warm indicator + accurate counter + + 发布 CTA
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(next_warm, |row| {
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
        let show_native = self.should_display_native_webview();
        let has_ready_url = self.active_stage_target().is_some();
        let active_warm = self.active_slot_is_warm_ready();
        let stage_error = self.state.stage_error.clone();
        let show_cover_card =
            stage_error.is_some() || !has_ready_url || (!active_warm && self.state.stage_loading);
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
            .when(cfg!(not(target_os = "macos")) && stage_error.is_none(), |el| {
                if let Some(ref cef_surf) = self.cef_surface {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .size_full()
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
                        .inset_0()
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
            .when(
                cfg!(target_os = "macos") && !is_headless_test_env(),
                |el| {
                    let entity_for_canvas = entity.clone();
                    el.child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, cx| {
                                #[cfg(target_os = "macos")]
                                entity_for_canvas.update(cx, |this, wcx| {
                                    this.sync_native_wkwebview(window, bounds, show_native, wcx);
                                });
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
                if this.state.handle_wheel_step(dy) {
                    this.transition_to_current_slide(cx);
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
