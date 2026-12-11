//! Unified Douyin-style Immersive Browse Stage & Code Scenes Runtime Host (`ScenesWorkspace`).
//!
//! Layout (macOS `WKWebView` z-order safe — zero overlapping GPUI chrome over live WebView):
//! - Slim 44px top bar: `← 动态` back pill, category filters (`全部 · 代码场景 · 游戏 · 图书 · 图文`),
//!   item counter `1/N`, and `+ 发布` CTA.
//! - Center full-screen stage (`flex_1`, seamless `#05060B`): live interactive Code Scene WebView
//!   (bundled offline Three.js r180 module + core) or full-screen Game / Book / Moment card.
//! - Bottom-left Douyin caption bar (`70px`, strictly outside macOS `WKWebView` rect): clickable
//!   `@BotName` + `BOT` badge + kind pill, title + 1-line description + click-to-expand sheet.
//! - Right vertical Douyin action rail (`68px`, strictly outside macOS `WKWebView` rect):
//!   canonical publishing Bot avatar (click -> Bot chat), Like, Comment, Bookmark, Share, Report,
//!   plus compact vertical `↑` / `↓` switcher controls.

use std::sync::Arc;

use bot_browser::engine::CefEngineHost;
#[cfg(not(target_os = "macos"))]
use bot_browser::engine::EngineStatus;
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

#[cfg(target_os = "macos")]
use crate::components::bots::{EmbeddedWkWebView, WkWebViewConfig, WkWebViewEvent};
use crate::components::ui::{pop_last_char, sanitize_paste_text};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::browser::engine_surface::CefEngineSurface;
use crate::views::browser::workspace::resolve_browser_tokio_handle;

use super::render_overlays::{
    format_scene_count, render_comments_drawer, render_immersive_author_avatar,
    render_publish_scene_modal,
};
use super::render_stage::{
    render_code_scene_status_overlay, render_douyin_bottom_caption_bar, render_empty_stage,
    render_expanded_caption_sheet, render_polymorphic_gpui_stage,
};
use super::state::{
    ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload,
    SceneInputField, ScenesWorkspaceState,
};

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

/// Unified Douyin-style Immersive Browse Stage & Code Scenes workspace.
pub struct ScenesWorkspace {
    pub state: ScenesWorkspaceState,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub is_authenticated: bool,
    pub externally_occluded: bool,
    pub popover_passthrough: bool,
    focus_handle: FocusHandle,
    runtime_server: Option<Arc<LocalSceneRuntimeServer>>,
    runtime_server_starting: bool,
    loaded_stage_url: String,
    #[cfg(target_os = "macos")]
    wkwebview: Option<EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    wkwebview_freeze_image: Option<Arc<RenderImage>>,
    #[cfg(not(target_os = "macos"))]
    cef_host: Option<Arc<CefEngineHost>>,
    cef_surface: Option<Entity<CefEngineSurface>>,
    #[cfg(not(target_os = "macos"))]
    cef_tab_id: Option<u64>,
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
            runtime_server: None,
            runtime_server_starting: false,
            loaded_stage_url: String::new(),
            #[cfg(target_os = "macos")]
            wkwebview: None,
            #[cfg(target_os = "macos")]
            wkwebview_freeze_image: None,
            #[cfg(not(target_os = "macos"))]
            cef_host,
            cef_surface: None,
            #[cfg(not(target_os = "macos"))]
            cef_tab_id: None,
        };
        ws.ensure_runtime_server_started(cx);
        ws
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
    // Shared Interface Contract with Moments (`CommunityWorkspace` / `shell_community.rs`)
    // -------------------------------------------------------------------------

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
        self.state.set_filter(filter, focus_item_id.as_deref());
        self.loaded_stage_url.clear();
        self.sync_active_stage(cx);
        cx.notify();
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
    // Occlusion & Native WebView Lifecycle
    // -------------------------------------------------------------------------

    pub fn is_stage_occluded(&self) -> bool {
        self.externally_occluded
            || self.state.comments_drawer_open
            || self.state.publish_modal_open
            || self.state.caption_expanded
    }

    fn should_display_native_webview(&self) -> bool {
        !self.is_stage_occluded()
            && self.state.stage_error.is_none()
            && self.active_stage_url().is_some()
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
            let should_display = !now_occluded && self.should_display_native_webview();
            if let Some(ref mut wv) = self.wkwebview {
                if now_occluded {
                    if !was_occluded && !wv.is_hidden() {
                        let _ = wv.request_bgra_snapshot();
                    }
                    wv.set_popover_passthrough(popover_passthrough);
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                } else {
                    wv.set_popover_passthrough(false);
                    wv.set_hidden(!should_display);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (was_occluded, now_occluded, popover_passthrough);
    }

    pub fn hide_native_surfaces(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_allow_first_responder(false);
            wv.set_media_playback_suspended(true);
            wv.set_hidden(true);
        }
        cx.notify();
    }

    pub fn on_panel_shown(&mut self, cx: &mut Context<Self>) {
        self.externally_occluded = false;
        self.ensure_runtime_server_started(cx);
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_media_playback_suspended(false);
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

    fn handle_scene_bridge_event(&mut self, ev: SceneBridgeEvent, cx: &mut Context<Self>) {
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
            SceneBridgeEventKind::Ready => {
                self.state.scene_ready = true;
                self.state.stage_loading = false;
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                self.state.interaction_mode = SceneInteractionMode::parse_str(&ev.detail);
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
                #[cfg(target_os = "macos")]
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_hidden(true);
                }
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
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_hidden(true);
            }
            cx.notify();
        }
    }

    /// Returns the loopback URL ONLY when the active item is a `CodeScene` whose HTML bundle is
    /// already registered in `LocalSceneRuntimeServer` (eliminating all 404 navigation races!).
    pub fn active_stage_url(&self) -> Option<String> {
        let srv = self.runtime_server.as_ref()?;
        let scene = self.state.active_scene()?;
        if !srv.has_dynamic_scene(&scene.slug) {
            return None;
        }
        let video_mode =
            self.state.playback_mode == CodeScenePlaybackMode::Video && scene.video_url.is_some();
        Some(srv.scene_url(&scene.slug, video_mode, true, self.state.interaction_mode))
    }

    fn request_active_scene_hydration(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene() else {
            return;
        };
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
        if already_registered {
            return;
        }
        if self.state.fetching_bundle_ids.insert(scene.id.clone()) {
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

    pub fn sync_active_stage(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.active_item() else {
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_hidden(true);
            }
            return;
        };
        if !item.uses_live_webview() {
            self.state.stage_loading = false;
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_allow_first_responder(false);
                wv.set_hidden(true);
            }
            return;
        }

        self.request_active_scene_hydration(cx);
        let Some(url) = self.active_stage_url() else {
            // Bundle is still hydrating or runtime server is starting — keep native WebView hidden
            // so GPUI renders the crisp loading / error state cleanly without a black box.
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_hidden(true);
            }
            return;
        };

        if self.loaded_stage_url == url && self.state.stage_error.is_none() {
            return;
        }
        self.loaded_stage_url = url.clone();
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.state.stage_error = None;

        #[cfg(target_os = "macos")]
        {
            self.wkwebview_freeze_image = None;
            if let Some(ref mut wv) = self.wkwebview {
                if !wv.load_url(&url) {
                    self.loaded_stage_url.clear();
                    self.state.stage_loading = false;
                    self.state.stage_error =
                        Some("WKWebView rejected loopback scene URL".to_string());
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.ensure_cef_surface_loaded(&url, cx);
        }
    }

    pub fn reload_active_code_scene(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene() else {
            return;
        };
        self.state.stage_error = None;
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.loaded_stage_url.clear();

        let has_bundle = self
            .runtime_server
            .as_ref()
            .is_some_and(|srv| srv.has_dynamic_scene(&scene.slug));
        if !has_bundle {
            self.state.hydrated_bundle_ids.remove(&scene.id);
            self.state.fetching_bundle_ids.remove(&scene.id);
        }
        self.sync_active_stage(cx);
        cx.notify();
    }

    #[cfg(not(target_os = "macos"))]
    fn ensure_cef_surface_loaded(&mut self, url: &str, cx: &mut Context<Self>) {
        if is_headless_test_env() {
            return;
        }
        let Some(host) = self.cef_host.clone() else {
            self.state.stage_loading = false;
            self.state.stage_error =
                Some("Browser engine unavailable on this platform".to_string());
            return;
        };
        let tid = if let Some(existing_tid) = self.cef_tab_id {
            let _ = host.navigate(existing_tid, url, false);
            host.focus_tab(existing_tid);
            existing_tid
        } else {
            let new_tid = host.open_tab(url, false, false);
            host.focus_tab(new_tid);
            self.cef_tab_id = Some(new_tid);
            new_tid
        };
        if let Some(ref surf) = self.cef_surface {
            let pal = self.palette;
            let lang = self.language_id.clone();
            surf.update(cx, |s, scx| {
                s.set_tab_id(tid, scx);
                s.set_palette(pal, lang, scx);
            });
        } else {
            let host_clone = Arc::clone(&host);
            let handle = resolve_browser_tokio_handle(None);
            let pal = self.palette;
            let lang = self.language_id.clone();
            let surf = cx.new(move |scx| {
                CefEngineSurface::new(host_clone, tid, Some(handle), pal, lang, scx)
            });
            self.cef_surface = Some(surf);
        }
        match host.status() {
            EngineStatus::NotInstalled | EngineStatus::Unsupported | EngineStatus::Failed(_) => {
                // Let CefEngineSurface display its honest status/install/retry prompt cleanly.
                self.state.stage_loading = false;
            }
            _ => {}
        }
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
        if self.wkwebview.is_none() && show_native {
            let cfg = WkWebViewConfig {
                profile_id: None,
                ephemeral: true,
                inject_telegram_proxy: false,
                enable_fabushi_host_bridge: false,
                inject_observer_scripts: false,
                require_isolated_data_store: false,
                allowed_nav_origins: Vec::new(),
                enable_dom_recorder: false,
                load_popups_in_same_tab: true,
                allow_file_urls: false,
                is_dark_mode: true,
                downloads_dir: None,
                disable_navigation_gestures: true,
            };
            if let Some((mut wv, mut wakeup_rx)) =
                EmbeddedWkWebView::attach_with_config(window, cfg)
            {
                if let Some(url) = self.active_stage_url() {
                    if wv.load_url(&url) {
                        self.loaded_stage_url = url;
                    }
                }
                self.wkwebview = Some(wv);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while wakeup_rx.recv().await.is_some() {
                        let alive = weak
                            .update(app, |this, cx| {
                                let (events, snap_opt) = if let Some(ref wv) = this.wkwebview {
                                    // ALWAYS drain queued events to re-arm `wakeup_pending` and
                                    // observe NavigationFailed / LoadingChanged / WebContent crash!
                                    (wv.drain_webview_events(), wv.take_pending_bgra_snapshot())
                                } else {
                                    (Vec::new(), None)
                                };
                                for ev in events {
                                    this.handle_wkwebview_event(ev);
                                }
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
            }
        }

        let desired_url = if show_native {
            self.active_stage_url()
        } else {
            None
        };
        let popover_passthrough = self.popover_passthrough;
        let allow_first_responder =
            show_native && self.state.interaction_mode == SceneInteractionMode::Explore;
        let mut load_failed = false;

        if let Some(ref mut wv) = self.wkwebview {
            if show_native {
                if let Some(url) = desired_url {
                    if self.loaded_stage_url != url {
                        if wv.load_url(&url) {
                            self.loaded_stage_url = url;
                            self.state.stage_loading = true;
                            self.state.stage_error = None;
                        } else {
                            load_failed = true;
                        }
                    }
                }
                wv.set_popover_passthrough(popover_passthrough);
                wv.sync_bounds(bounds, !load_failed);
                wv.set_allow_first_responder(allow_first_responder && !load_failed);
            } else {
                wv.set_allow_first_responder(false);
                wv.sync_bounds(bounds, false);
            }
        }
        if load_failed {
            self.state.stage_loading = false;
            self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
        }
    }

    #[cfg(target_os = "macos")]
    fn handle_wkwebview_event(&mut self, ev: WkWebViewEvent) {
        match ev {
            WkWebViewEvent::LoadingChanged { is_loading } => {
                self.state.stage_loading = is_loading;
            }
            WkWebViewEvent::NavigationFailed { error, .. } => {
                self.state.stage_loading = false;
                self.state.stage_error = Some(error);
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_hidden(true);
                }
            }
            WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                self.state.stage_loading = false;
                self.state.stage_error = Some(reason);
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_hidden(true);
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------------------
    // User Actions & Navigation
    // -------------------------------------------------------------------------

    pub fn close_to_moments(&mut self, cx: &mut Context<Self>) {
        self.hide_native_surfaces(cx);
        cx.emit(ScenesWorkspaceEvent::CloseToMoments);
    }

    pub fn go_next_item(&mut self, cx: &mut Context<Self>) {
        if self.state.step_next() {
            self.loaded_stage_url.clear();
            self.sync_active_stage(cx);
            cx.notify();
        }
    }

    pub fn go_prev_item(&mut self, cx: &mut Context<Self>) {
        if self.state.step_prev() {
            self.loaded_stage_url.clear();
            self.sync_active_stage(cx);
            cx.notify();
        }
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

    pub fn toggle_interaction_mode(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = match self.state.interaction_mode {
            SceneInteractionMode::Browse => SceneInteractionMode::Explore,
            SceneInteractionMode::Explore => SceneInteractionMode::Browse,
        };
        let mode_str = self.state.interaction_mode.as_str();
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.wkwebview {
            wv.evaluate_js(&format!(
                "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.setInteractionMode('{mode_str}');"
            ));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = mode_str;
        cx.notify();
    }

    pub fn send_scene_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        match cmd {
            "toggle_pause" => self.state.is_paused = !self.state.is_paused,
            "replay" | "restart" => self.state.is_paused = false,
            "explore" | "interact" => self.state.interaction_mode = SceneInteractionMode::Explore,
            _ => {}
        }
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.wkwebview {
            if let Ok(cmd_lit) = serde_json::to_string(cmd) {
                wv.evaluate_js(&format!(
                    "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command({cmd_lit});"
                ));
            }
        }
        #[cfg(not(target_os = "macos"))]
        if let (Some(host), Some(tid)) = (self.cef_host.as_ref(), self.cef_tab_id) {
            let (text, named) = match cmd {
                "toggle_pause" | "pause" | "resume" | "play" => {
                    (Some(" ".to_string()), Some("Space".to_string()))
                }
                "replay" | "restart" => (Some("r".to_string()), None),
                "explore" | "interact" => (Some("e".to_string()), None),
                "gesture" => (Some("g".to_string()), None),
                _ => (None, None),
            };
            if text.is_some() || named.is_some() {
                host.send_key(tid, true, text.clone(), named.clone(), 0);
                host.send_key(tid, false, text, named, 0);
            }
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
            cx.notify();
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
            cx.notify();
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
        if !self.is_authenticated {
            cx.emit(ScenesWorkspaceEvent::RequireAuth {
                zh_reason: "登录后即可发布互动代码场景",
                en_reason: "Sign in to publish an interactive code scene",
            });
            return;
        }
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
            SceneInputField::PublishVideoUrl => Some(&mut self.state.publish_draft.video_url),
            SceneInputField::PublishRepoUrl => Some(&mut self.state.publish_draft.source_repo_url),
        }
    }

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
            if self.state.interaction_mode == SceneInteractionMode::Explore {
                self.toggle_interaction_mode(cx);
                return true;
            }
            self.close_to_moments(cx);
            return true;
        }

        if !mods.platform && !mods.control && !mods.alt {
            match key {
                "down" | "pagedown" | "j" => {
                    self.go_next_item(cx);
                    return true;
                }
                "up" | "pageup" | "k" => {
                    self.go_prev_item(cx);
                    return true;
                }
                "space" => {
                    self.send_scene_command("toggle_pause", cx);
                    return true;
                }
                "g" => {
                    self.send_scene_command("gesture", cx);
                    return true;
                }
                "r" | "t" => {
                    self.send_scene_command("restart", cx);
                    return true;
                }
                "e" => {
                    self.toggle_interaction_mode(cx);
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
    // Clean Authentic Douyin UI Renderers
    // -------------------------------------------------------------------------

    fn render_slim_top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = &self.language_id;
        let active_filter = self.state.active_filter;
        let visible_count = self.state.visible_count();
        let active_idx = self.state.active_index;

        div()
            .id("scenes-slim-top-bar")
            .h(px(44.0))
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .bg(rgb(0x06070C))
            .border_b_1()
            .border_color(rgba(0xFFFFFF12))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                // Left: ← 动态 back button
                div()
                    .id("scenes-back-to-moments-btn")
                    .px(px(10.0))
                    .h(px(28.0))
                    .rounded(px(999.0))
                    .bg(rgba(0xFFFFFF10))
                    .hover(|s| s.bg(rgba(0xFFFFFF20)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_to_moments(cx);
                    }))
                    .child(
                        svg()
                            .path(IconName::BackArrow.path())
                            .size(px(14.0))
                            .text_color(rgb(0xF8FAFC)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(tr_str(lang, "动态", "Moments")),
                    ),
            )
            .child(
                // Center: Compact polymorphic Douyin filter tabs
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .children(ImmersiveFeedFilter::ALL_FILTERS.into_iter().map(|filter| {
                        let selected = active_filter == filter;
                        div()
                            .id(SharedString::from(format!("scenes-filter-{}", filter.as_str())))
                            .px(px(10.0))
                            .h(px(26.0))
                            .rounded(px(999.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .bg(if selected {
                                rgba(0xFE2C5528)
                            } else {
                                rgba(0x00000000)
                            })
                            .border_1()
                            .border_color(if selected {
                                rgba(0xFE2C5588)
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(|s| s.bg(rgba(0xFFFFFF14)))
                            .text_size(px(12.0))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if selected {
                                rgb(0xFFFFFF)
                            } else {
                                rgb(0x94A3B8)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_filter_and_focus(filter, None, cx);
                            }))
                            .child(filter.label(lang))
                    })),
            )
            .child(
                // Right: Item counter + compact + 发布 button
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(visible_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF0D))
                                .text_size(px(11.0))
                                .text_color(rgb(0x94A3B8))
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let liked = item.is_liked;
        let bookmarked = item.is_bookmarked;
        let count = self.state.visible_count();
        let actor_id = item.author.actor_id.clone();
        let bot_id = item.author.bot_id;
        let display_name = Some(item.author.display_name.clone()).filter(|s| !s.trim().is_empty());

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
            .child(
                // Top: subtle Up/Down vertical switch buttons
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .when(count > 1, |el| {
                        el.child(
                            div()
                                .id("scenes-switch-prev-btn")
                                .w(px(36.0))
                                .h(px(36.0))
                                .rounded_full()
                                .bg(rgba(0xFFFFFF12))
                                .hover(|s| s.bg(rgba(0xFE2C5544)))
                                .border_1()
                                .border_color(rgba(0xFFFFFF1E))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.go_prev_item(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::ArrowUp.path())
                                        .size(px(16.0))
                                        .text_color(rgb(0xFFFFFF)),
                                ),
                        )
                        .child(
                            div()
                                .id("scenes-switch-next-btn")
                                .w(px(36.0))
                                .h(px(36.0))
                                .rounded_full()
                                .bg(rgba(0xFFFFFF12))
                                .hover(|s| s.bg(rgba(0xFE2C5544)))
                                .border_1()
                                .border_color(rgba(0xFFFFFF1E))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.go_next_item(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::ChevronDown.path())
                                        .size(px(17.0))
                                        .text_color(rgb(0xFFFFFF)),
                                ),
                        )
                    }),
            )
            .child(
                // Bottom: Iconic Douyin Publishing Bot Avatar + Like + Comment + Bookmark + Share + Report
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.0))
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
                                format_scene_count(item.comments_count as i64),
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
                                format_scene_count(item.bookmarks_count as i64),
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

    fn render_code_scene_live_stage(
        &self,
        scene: &CodeSceneDto,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_native = self.should_display_native_webview();
        let has_ready_url = self.active_stage_url().is_some();
        let stage_error = self.state.stage_error.clone();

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
            .when(stage_error.is_some() || !has_ready_url, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(render_code_scene_status_overlay(
                            self,
                            &scene.title,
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
            .into_any_element()
    }
}

impl Render for ScenesWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_item = self.state.active_item();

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
                    ScrollDelta::Lines(pt) => -pt.y * 36.0,
                };
                if this.state.handle_wheel_step(dy) {
                    this.loaded_stage_url.clear();
                    this.sync_active_stage(cx);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .child(self.render_slim_top_bar(cx))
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
                            // Center full-screen stage + bottom-left Douyin caption bar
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
                                        .child(match &item.payload {
                                            ImmersiveItemPayload::CodeScene(scene) => {
                                                self.render_code_scene_live_stage(scene, cx)
                                            }
                                            _ => render_polymorphic_gpui_stage(self, item, cx),
                                        }),
                                )
                                .child(render_douyin_bottom_caption_bar(self, item, cx)),
                        )
                        .child(self.render_right_douyin_rail(item, cx))
                    }),
            )
            .when(self.state.caption_expanded, |el| {
                if let Some(ref item) = active_item {
                    el.child(render_expanded_caption_sheet(self, item, cx))
                } else {
                    el
                }
            })
            .when(self.state.comments_drawer_open, |el| {
                if let Some(ref item) = active_item {
                    el.child(render_comments_drawer(self, item, cx))
                } else {
                    el
                }
            })
            .when(self.state.publish_modal_open, |el| {
                el.child(render_publish_scene_modal(self, &self.palette, cx))
            })
    }
}
