//! Douyin-style vertical swipeable interactive Code Scenes workspace (`ScenesWorkspace`).
//!
//! Renders a full-bleed dark cinema stage centered on a 4:5 live WebGL2/Three.js viewport:
//! - macOS: native GPU-accelerated `EmbeddedWkWebView` anchored strictly to the stage rect
//!   with zero overlapping GPUI chrome and BGRA8 freeze-frame occlusion safety.
//! - Windows & Linux: cross-platform `CefEngineSurface` (CEF 156 BGRA8 offscreen rendering)
//!   backed by the shared `CefEngineHost`.
//! - Headless / offline test mode: clean poster preview + full state-machine fidelity.

use std::sync::Arc;

use bot_browser::engine::CefEngineHost;
use fabushi_harness::scenes::{
    DynamicSceneRegistration, LocalSceneRuntimeServer, SCENE_SLUG_THE_PILOT, SceneBridgeEvent,
    SceneBridgeEventKind, SceneInteractionMode, builtin_scene_by_slug,
    builtin_scene_poster_by_slug,
};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeScenePlaybackMode,
    CreateCodeSceneRequest, SceneEngagementResponse,
};

#[cfg(target_os = "macos")]
use crate::components::bots::{EmbeddedWkWebView, WkWebViewConfig};
use crate::components::ui::{pop_last_char, sanitize_paste_text};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::browser::CefEngineSurface;

use super::render_overlays::{
    format_scene_count, parse_avatar_hex, render_comments_drawer, render_left_cinema_info_panel,
    render_publish_scene_modal,
};
use super::state::{SceneInputField, ScenesWorkspaceState};

/// Typed events emitted by [`ScenesWorkspace`] to `AppShell` (`shell_scenes.rs`).
#[derive(Debug, Clone)]
pub enum ScenesWorkspaceEvent {
    RefreshFeed {
        tab: CodeSceneFeedTab,
    },
    ToggleLike {
        scene_id: String,
    },
    ToggleBookmark {
        scene_id: String,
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
    ShareSceneToChat {
        title: String,
        summary: String,
        url: Option<String>,
    },
    ReportScene {
        scene_id: String,
        title: String,
    },
    OpenExternalUrl(String),
    RequireAuth {
        zh_reason: &'static str,
        en_reason: &'static str,
    },
}

fn decode_jpeg_to_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let mut rgba = decoded.into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    // GPUI 0.2.2 expects BGRA8 pixel layout in RenderImage.
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

fn is_headless_test_env() -> bool {
    std::env::var("GPUI_OFFLINE_TEST").is_ok()
        || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").is_ok()
}

/// Full-bleed Douyin-style vertical interactive Code Scenes GPUI workspace.
pub struct ScenesWorkspace {
    pub state: ScenesWorkspaceState,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub is_authenticated: bool,
    pub externally_occluded: bool,
    pub popover_passthrough: bool,
    pub focus_handle: FocusHandle,
    tokio_handle: Option<tokio::runtime::Handle>,
    runtime_server: Option<Arc<LocalSceneRuntimeServer>>,
    runtime_starting: bool,
    loaded_stage_url: String,
    the_pilot_poster_image: Option<Arc<RenderImage>>,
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

impl EventEmitter<ScenesWorkspaceEvent> for ScenesWorkspace {}

impl Focusable for ScenesWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ScenesWorkspace {
    pub fn new(
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
        tokio_handle: Option<tokio::runtime::Handle>,
        cef_host: Option<Arc<CefEngineHost>>,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(target_os = "macos")]
        let _ = cef_host;
        let the_pilot_poster_image = builtin_scene_poster_by_slug(SCENE_SLUG_THE_PILOT)
            .and_then(|(bytes, _)| decode_jpeg_to_render_image(bytes));
        let mut ws = Self {
            state: ScenesWorkspaceState::new(),
            palette,
            language_id: language_id.into(),
            is_authenticated: false,
            externally_occluded: false,
            popover_passthrough: false,
            focus_handle: cx.focus_handle(),
            tokio_handle,
            runtime_server: None,
            runtime_starting: false,
            loaded_stage_url: String::new(),
            the_pilot_poster_image,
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
        if let Some(ref surf) = self.cef_surface {
            let lang = self.language_id.clone();
            surf.update(cx, |s, scx| s.set_palette(palette, lang, scx));
        }
        cx.notify();
    }

    pub fn set_language(&mut self, language_id: impl Into<String>, cx: &mut Context<Self>) {
        self.language_id = language_id.into();
        if let Some(ref surf) = self.cef_surface {
            let pal = self.palette;
            let lang = self.language_id.clone();
            surf.update(cx, |s, scx| s.set_palette(pal, lang, scx));
        }
        cx.notify();
    }

    pub fn set_authenticated(&mut self, authenticated: bool) {
        self.is_authenticated = authenticated;
    }

    pub fn has_focused_text_input(&self) -> bool {
        self.state.active_input != SceneInputField::None
    }

    pub fn blur_text_input(&mut self, cx: &mut Context<Self>) {
        if self.state.active_input != SceneInputField::None {
            self.state.active_input = SceneInputField::None;
            cx.notify();
        }
    }

    pub fn is_stage_occluded(&self) -> bool {
        self.externally_occluded
            || self.state.comments_drawer_open
            || self.state.publish_modal_open
    }

    /// Synchronizes external shell occlusion state (Settings, Modals, Account Popover, etc.).
    pub fn set_externally_occluded(
        &mut self,
        occluded: bool,
        popover_passthrough: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = self.externally_occluded != occluded
            || self.popover_passthrough != popover_passthrough;
        self.externally_occluded = occluded;
        self.popover_passthrough = popover_passthrough;

        let hide_stage = self.is_stage_occluded();
        #[cfg(target_os = "macos")]
        let allow_first_responder = !popover_passthrough && !self.has_focused_text_input();
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            if hide_stage {
                let _ = wv.request_bgra_snapshot();
                wv.set_allow_first_responder(false);
                wv.set_hidden(true);
            } else {
                wv.set_popover_passthrough(popover_passthrough);
                wv.set_allow_first_responder(allow_first_responder);
            }
        }
        if let Some(ref surf) = self.cef_surface {
            surf.update(cx, |s, _| {
                s.set_interactive_enabled(!hide_stage && !popover_passthrough);
            });
        }
        if changed {
            cx.notify();
        }
    }

    /// Hides native WebView / CEF surfaces cleanly when navigating away from `ActiveWorkspacePanel::Scenes`.
    pub fn hide_native_surfaces(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_allow_first_responder(false);
            wv.set_media_playback_suspended(true);
            wv.set_hidden(true);
        }
        if let Some(ref surf) = self.cef_surface {
            surf.update(cx, |s, scx| {
                s.set_interactive_enabled(false);
                s.set_visible(false, scx);
            });
        }
    }

    /// Resumes playback when returning to `ActiveWorkspacePanel::Scenes`.
    pub fn on_panel_shown(&mut self, cx: &mut Context<Self>) {
        self.ensure_runtime_server_started(cx);
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_media_playback_suspended(false);
        }
        if let Some(ref surf) = self.cef_surface {
            let interactive = !self.is_stage_occluded();
            surf.update(cx, |s, scx| {
                s.set_visible(true, scx);
                s.set_interactive_enabled(interactive);
            });
        }
        self.request_active_scene_hydration(cx);
        cx.notify();
    }

    fn ensure_runtime_server_started(&mut self, cx: &mut Context<Self>) {
        if self.runtime_server.is_some() || self.runtime_starting || is_headless_test_env() {
            return;
        }
        self.runtime_starting = true;
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        let (ready_tx, ready_rx) = futures::channel::oneshot::channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded::<SceneBridgeEvent>();

        handle.spawn(async move {
            match LocalSceneRuntimeServer::start().await {
                Ok(server) => {
                    let server_arc = Arc::new(server);
                    let mut rx = server_arc.subscribe_events();
                    let _ = ready_tx.send(Ok(Arc::clone(&server_arc)));
                    loop {
                        match rx.recv().await {
                            Ok(ev) => {
                                if ev_tx.unbounded_send(ev).is_err() {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            }
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if let Ok(Ok(server_arc)) = ready_rx.await {
                let _ = weak.update(app, |this, cx| {
                    this.runtime_server = Some(server_arc);
                    this.runtime_starting = false;
                    this.sync_active_scene_to_stage(cx);
                    cx.notify();
                });
            } else {
                let _ = weak.update(app, |this, cx| {
                    this.runtime_starting = false;
                    cx.notify();
                });
                return;
            }
            while let Some(ev) = ev_rx.next().await {
                let alive = weak
                    .update(app, |this, cx| {
                        this.handle_scene_bridge_event(ev, cx);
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

    fn handle_scene_bridge_event(&mut self, ev: SceneBridgeEvent, cx: &mut Context<Self>) {
        match ev.kind {
            SceneBridgeEventKind::SwipeNext => {
                if !self.is_stage_occluded() {
                    self.go_next_scene(cx);
                }
            }
            SceneBridgeEventKind::SwipePrev => {
                if !self.is_stage_occluded() {
                    self.go_prev_scene(cx);
                }
            }
            SceneBridgeEventKind::Ready => {
                self.state.scene_ready = true;
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                let mode = SceneInteractionMode::parse_str(&ev.detail);
                if self.state.interaction_mode != mode {
                    self.state.interaction_mode = mode;
                    cx.notify();
                }
            }
        }
    }

    /// Registers a server-fetched or freshly published HTML scene bundle into the local loopback
    /// runtime server and reloads the stage if it is currently selected.
    pub fn register_dynamic_bundle(
        &mut self,
        scene_id: &str,
        entry: DynamicSceneRegistration,
        cx: &mut Context<Self>,
    ) {
        let slug = entry.slug.clone();
        self.state.hydrated_bundle_ids.insert(scene_id.to_string());
        if let Some(ref srv) = self.runtime_server {
            srv.register_dynamic_scene(entry);
        }
        if self
            .state
            .active_scene()
            .is_some_and(|s| s.slug == slug || s.id == scene_id)
        {
            self.loaded_stage_url.clear();
            self.sync_active_scene_to_stage(cx);
        }
        cx.notify();
    }

    /// Computes the active loopback runtime URL for the currently selected scene & playback mode.
    pub fn active_stage_url(&self) -> Option<String> {
        let srv = self.runtime_server.as_ref()?;
        let scene = self.state.active_scene()?;
        let video_mode = self.state.playback_mode == CodeScenePlaybackMode::Video
            && scene.video_url.is_some();
        Some(srv.scene_url(
            &scene.slug,
            video_mode,
            true,
            self.state.interaction_mode,
        ))
    }

    fn request_active_scene_hydration(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene().cloned() else {
            return;
        };
        if self.state.recorded_view_ids.insert(scene.id.clone()) {
            cx.emit(ScenesWorkspaceEvent::RecordView {
                scene_id: scene.id.clone(),
            });
        }
        if !scene.is_builtin
            && builtin_scene_by_slug(&scene.slug).is_none()
            && !self.state.hydrated_bundle_ids.contains(&scene.id)
        {
            cx.emit(ScenesWorkspaceEvent::FetchSceneBundle {
                scene_id: scene.id,
                slug: scene.slug,
                title: scene.title,
                video_url: scene.video_url,
                cover_image_url: scene.cover_image_url,
            });
        }
    }

    pub fn sync_active_scene_to_stage(&mut self, cx: &mut Context<Self>) {
        self.request_active_scene_hydration(cx);
        let Some(url) = self.active_stage_url() else {
            return;
        };
        if self.loaded_stage_url == url {
            return;
        }
        self.loaded_stage_url = url.clone();
        self.state.scene_ready = false;

        #[cfg(target_os = "macos")]
        {
            self.wkwebview_freeze_image = None;
            if let Some(ref mut wv) = self.wkwebview {
                wv.load_url(&url);
            }
        }

        #[cfg(not(target_os = "macos"))]
        self.ensure_cef_surface_loaded(&url, cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn ensure_cef_surface_loaded(&mut self, url: &str, cx: &mut Context<Self>) {
        if is_headless_test_env() {
            return;
        }
        let Some(ref host) = self.cef_host else {
            return;
        };
        if let Some(tab_id) = self.cef_tab_id {
            let _ = host.navigate(tab_id, url, false);
            host.focus_tab(tab_id);
        } else {
            let tab_id = host.open_tab(url, false, false);
            host.focus_tab(tab_id);
            self.cef_tab_id = Some(tab_id);
            let host_clone = Arc::clone(host);
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            let pal = self.palette;
            let lang = self.language_id.clone();
            let surf = cx.new(move |scx| {
                CefEngineSurface::new(host_clone, tab_id, Some(handle), pal, lang, scx)
            });
            self.cef_surface = Some(surf);
        }
    }

    #[cfg(target_os = "macos")]
    fn sync_native_wkwebview(
        &mut self,
        window: &mut Window,
        bounds: Bounds<Pixels>,
        show_native: bool,
        cx: &mut Context<Self>,
    ) {
        if EmbeddedWkWebView::is_headless_or_offline_test_env() {
            return;
        }
        if let Some(ref mut wv) = self.wkwebview {
            if !wv.matches_window(window) {
                wv.destroy();
                self.wkwebview = None;
            }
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
            };
            if let Some((mut wv, mut wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg)
            {
                if let Some(url) = self.active_stage_url() {
                    self.loaded_stage_url = url.clone();
                    wv.load_url(&url);
                }
                self.wkwebview = Some(wv);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while wakeup_rx.recv().await.is_some() {
                        let alive = weak
                            .update(app, |this, cx| {
                                if let Some(ref wv) = this.wkwebview {
                                    if let Some(snap) = wv.take_pending_bgra_snapshot() {
                                        if let Some(buf) = image::RgbaImage::from_raw(
                                            snap.width,
                                            snap.height,
                                            snap.bgra,
                                        ) {
                                            this.wkwebview_freeze_image = Some(Arc::new(
                                                RenderImage::new(vec![image::Frame::new(buf)]),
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
            }
        }
        let desired_url = if show_native {
            self.active_stage_url()
        } else {
            None
        };
        let popover_passthrough = self.popover_passthrough;
        let allow_first_responder = !popover_passthrough && !self.has_focused_text_input();
        if let Some(ref mut wv) = self.wkwebview {
            if show_native {
                if let Some(url) = desired_url {
                    if self.loaded_stage_url != url {
                        self.loaded_stage_url = url.clone();
                        wv.load_url(&url);
                    }
                }
                wv.set_popover_passthrough(popover_passthrough);
                wv.set_allow_first_responder(allow_first_responder);
            } else {
                wv.set_allow_first_responder(false);
            }
            wv.sync_bounds(bounds, show_native);
        }
    }

    /// Dispatches a live scene control (`toggle_pause`, `replay`, `explore`, `gesture`, `play`)
    /// directly into the active WebGL2 scene.
    pub fn send_scene_command(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        match cmd {
            "toggle_pause" => {
                self.state.is_paused = !self.state.is_paused;
            }
            "explore" => {
                self.state.interaction_mode = SceneInteractionMode::Explore;
                self.state.is_paused = false;
            }
            "replay" => {
                self.state.is_paused = false;
                self.state.interaction_mode = SceneInteractionMode::Browse;
            }
            _ => {}
        }

        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.wkwebview {
            let js = format!(
                "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command({cmd:?});"
            );
            wv.evaluate_js(&js);
        }

        #[cfg(not(target_os = "macos"))]
        if let (Some(host), Some(tab_id)) = (&self.cef_host, self.cef_tab_id) {
            let (text, named) = match cmd {
                "toggle_pause" | "play" => (Some(" ".to_string()), Some("Space".to_string())),
                "replay" => (Some("t".to_string()), None),
                "explore" => (Some("e".to_string()), None),
                "gesture" => (Some("g".to_string()), None),
                _ => (None, None),
            };
            if text.is_some() || named.is_some() {
                host.send_key(tab_id, true, text.clone(), named.clone(), 0);
                host.send_key(tab_id, false, text, named, 0);
            }
        }
        cx.notify();
    }

    pub fn toggle_interaction_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.state.interaction_mode {
            SceneInteractionMode::Browse => SceneInteractionMode::Explore,
            SceneInteractionMode::Explore => SceneInteractionMode::Browse,
        };
        self.state.interaction_mode = next;
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.wkwebview {
            let js = format!(
                "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.setInteractionMode({:?});",
                next.as_str()
            );
            wv.evaluate_js(&js);
        }
        #[cfg(not(target_os = "macos"))]
        if next == SceneInteractionMode::Explore {
            self.send_scene_command("explore", cx);
        } else {
            self.loaded_stage_url.clear();
            self.sync_active_scene_to_stage(cx);
        }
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
        self.sync_active_scene_to_stage(cx);
        cx.notify();
    }

    pub fn go_next_scene(&mut self, cx: &mut Context<Self>) {
        if self.state.step_next() {
            self.loaded_stage_url.clear();
            self.sync_active_scene_to_stage(cx);
            cx.notify();
        }
    }

    pub fn go_prev_scene(&mut self, cx: &mut Context<Self>) {
        if self.state.step_prev() {
            self.loaded_stage_url.clear();
            self.sync_active_scene_to_stage(cx);
            cx.notify();
        }
    }

    pub fn select_scene_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let dir = if index >= self.state.active_index { 1 } else { -1 };
        if self.state.select_index_with_dir(index, dir) {
            self.loaded_stage_url.clear();
            self.sync_active_scene_to_stage(cx);
            cx.notify();
        }
    }

    pub fn select_feed_tab(&mut self, tab: CodeSceneFeedTab, cx: &mut Context<Self>) {
        self.state.set_tab(tab);
        self.loaded_stage_url.clear();
        self.sync_active_scene_to_stage(cx);
        cx.emit(ScenesWorkspaceEvent::RefreshFeed { tab });
        cx.notify();
    }

    pub fn handle_like_click(&mut self, cx: &mut Context<Self>) {
        if let Some(scene_id) = self.state.toggle_active_like_local() {
            if self.is_authenticated {
                cx.emit(ScenesWorkspaceEvent::ToggleLike { scene_id });
            }
            cx.notify();
        }
    }

    pub fn handle_bookmark_click(&mut self, cx: &mut Context<Self>) {
        if let Some(scene_id) = self.state.toggle_active_bookmark_local() {
            if self.is_authenticated {
                cx.emit(ScenesWorkspaceEvent::ToggleBookmark { scene_id });
            }
            cx.notify();
        }
    }

    pub fn handle_share_click(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene().cloned() else {
            return;
        };
        let summary = if scene.subtitle.trim().is_empty() {
            scene.description.chars().take(120).collect()
        } else {
            scene.subtitle.clone()
        };
        cx.emit(ScenesWorkspaceEvent::ShareSceneToChat {
            title: scene.title,
            summary,
            url: scene.source_repo_url.or(scene.video_url),
        });
    }

    pub fn handle_report_click(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.state.active_scene().cloned() else {
            return;
        };
        cx.emit(ScenesWorkspaceEvent::ReportScene {
            scene_id: scene.id,
            title: scene.title,
        });
    }

    pub fn open_external_url(&mut self, url: String, cx: &mut Context<Self>) {
        cx.emit(ScenesWorkspaceEvent::OpenExternalUrl(url));
    }

    pub fn open_comments_drawer(&mut self, cx: &mut Context<Self>) {
        let Some(scene_id) = self.state.active_scene().map(|s| s.id.clone()) else {
            return;
        };
        self.state.comments_drawer_open = true;
        self.state.comments_loading = true;
        self.set_externally_occluded(self.externally_occluded, self.popover_passthrough, cx);
        cx.emit(ScenesWorkspaceEvent::LoadComments { scene_id });
        cx.notify();
    }

    pub fn close_comments_drawer(&mut self, cx: &mut Context<Self>) {
        self.state.comments_drawer_open = false;
        if self.state.active_input == SceneInputField::CommentDraft {
            self.state.active_input = SceneInputField::None;
        }
        self.set_externally_occluded(self.externally_occluded, self.popover_passthrough, cx);
        cx.notify();
    }

    pub fn open_publish_modal(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            cx.emit(ScenesWorkspaceEvent::RequireAuth {
                zh_reason: "登录后即可上架自定义代码场景到视界",
                en_reason: "Sign in to publish custom code scenes to the feed",
            });
            return;
        }
        self.state.publish_modal_open = true;
        self.state.publish_draft.error_message = None;
        self.set_externally_occluded(self.externally_occluded, self.popover_passthrough, cx);
        cx.notify();
    }

    pub fn close_publish_modal(&mut self, cx: &mut Context<Self>) {
        self.state.publish_modal_open = false;
        self.state.active_input = SceneInputField::None;
        self.set_externally_occluded(self.externally_occluded, self.popover_passthrough, cx);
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
                zh_reason: "登录后即可发表场景评论",
                en_reason: "Sign in to post a comment",
            });
            return;
        }
        let Some(scene_id) = self.state.active_scene().map(|s| s.id.clone()) else {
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

    /// Handles text input & keyboard navigation shortcuts when `ScenesWorkspace` is active.
    pub fn handle_key_event(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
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

        // Non-input Douyin keyboard controls
        if key == "escape" {
            if self.state.publish_modal_open {
                self.close_publish_modal(cx);
                return true;
            }
            if self.state.comments_drawer_open {
                self.close_comments_drawer(cx);
                return true;
            }
            if self.state.interaction_mode == SceneInteractionMode::Explore {
                self.toggle_interaction_mode(cx);
                return true;
            }
            return false;
        }

        if !mods.platform && !mods.control && !mods.alt {
            match key {
                "down" | "pagedown" | "j" => {
                    self.go_next_scene(cx);
                    return true;
                }
                "up" | "pageup" | "k" => {
                    self.go_prev_scene(cx);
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
                "t" => {
                    self.send_scene_command("replay", cx);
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

    pub fn apply_server_scenes(&mut self, scenes: Vec<CodeSceneDto>, cx: &mut Context<Self>) {
        self.state.merge_server_scenes(scenes);
        self.sync_active_scene_to_stage(cx);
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
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.reset();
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
        self.set_externally_occluded(self.externally_occluded, self.popover_passthrough, cx);
        self.sync_active_scene_to_stage(cx);
        cx.notify();
    }

    pub fn on_publish_failed(&mut self, err: String, cx: &mut Context<Self>) {
        self.state.publish_draft.submitting = false;
        self.state.publish_draft.error_message = Some(err);
        cx.notify();
    }

    fn render_top_cinema_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = &self.language_id;
        let active_tab = self.state.active_tab;
        let visible_count = self.state.visible_count();
        let active_idx = self.state.active_index;
        let is_explore = self.state.interaction_mode == SceneInteractionMode::Explore;
        let info_open = self.state.info_panel_visible;
        let active_scene = self.state.active_scene();
        let has_video = active_scene.is_some_and(|s| s.video_url.is_some());
        let is_video_mode = self.state.playback_mode == CodeScenePlaybackMode::Video && has_video;

        let tabs = [
            (CodeSceneFeedTab::ForYou, tr_str(lang, "推荐", "For You")),
            (CodeSceneFeedTab::Featured, tr_str(lang, "精选", "Featured")),
            (CodeSceneFeedTab::Latest, tr_str(lang, "最新", "Latest")),
            (CodeSceneFeedTab::Saved, tr_str(lang, "收藏", "Saved")),
        ];

        div()
            .id("scenes-top-bar")
            .h(px(52.0))
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .bg(rgb(0x0B0C14))
            .border_b_1()
            .border_color(rgba(0xFFFFFF14))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                // Left: Brand + Douyin feed tabs
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("scenes-toggle-info-btn")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(9.0))
                            .bg(if info_open {
                                rgba(0xFFFFFF16)
                            } else {
                                rgba(0xFFFFFF0A)
                            })
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.info_panel_visible = !this.state.info_panel_visible;
                                cx.notify();
                            }))
                            .child(
                                svg()
                                    .path(IconName::HubScenes.path())
                                    .size(px(15.0))
                                    .text_color(rgb(0xFE2C55)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(tr_str(lang, "视界", "Scenes")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .children(tabs.into_iter().map(|(tab, label)| {
                                let selected = active_tab == tab;
                                div()
                                    .id(SharedString::from(format!("scenes-tab-{}", tab.as_str())))
                                    .px(px(10.0))
                                    .h(px(28.0))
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
                                        this.select_feed_tab(tab, cx);
                                    }))
                                    .child(label)
                            })),
                    )
                    .when(visible_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF0D))
                                .text_size(px(11.0))
                                .text_color(rgb(0x94A3B8))
                                .child(format!("{} / {}", active_idx + 1, visible_count)),
                        )
                    }),
            )
            .child(
                // Right: Mode toggles & Publish CTA
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(has_video, |el| {
                        el.child(
                            div()
                                .id("scenes-top-playback-toggle")
                                .px(px(10.0))
                                .h(px(30.0))
                                .rounded(px(999.0))
                                .cursor_pointer()
                                .bg(if is_video_mode {
                                    rgba(0x38BDF824)
                                } else {
                                    rgba(0x25F4EE22)
                                })
                                .border_1()
                                .border_color(if is_video_mode {
                                    rgba(0x38BDF888)
                                } else {
                                    rgba(0x25F4EE66)
                                })
                                .hover(|s| s.bg(rgba(0xFFFFFF20)))
                                .flex()
                                .items_center()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_video_mode {
                                    rgb(0x7DD3FC)
                                } else {
                                    rgb(0x5EEAD4)
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_playback_mode(cx);
                                }))
                                .child(if is_video_mode {
                                    tr_str(lang, "🎬 高清视频 · 切代码场景", "🎬 Video · Switch to Live Code")
                                } else {
                                    tr_str(lang, "⚡ 实时代码场景 · 切视频", "⚡ Live Code · Switch to Video")
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("scenes-top-interaction-toggle")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(999.0))
                            .cursor_pointer()
                            .bg(if is_explore {
                                rgba(0xA855F72E)
                            } else {
                                rgba(0xFFFFFF10)
                            })
                            .border_1()
                            .border_color(if is_explore {
                                rgba(0xA855F799)
                            } else {
                                rgba(0xFFFFFF1C)
                            })
                            .hover(|s| s.bg(rgba(0xFFFFFF1E)))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xF1F5F9))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_interaction_mode(cx);
                            }))
                            .child(if is_explore {
                                tr_str(lang, "🕹 自由交互中", "🕹 Explore Mode")
                            } else {
                                tr_str(lang, "↕ 滚轮上下切屏", "↕ Swipe Feed Mode")
                            }),
                    )
                    .child(
                        div()
                            .id("scenes-publish-open-btn")
                            .px(px(12.0))
                            .h(px(30.0))
                            .rounded(px(999.0))
                            .bg(rgb(0xFE2C55))
                            .hover(|s| s.bg(rgb(0xE11D48)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_publish_modal(cx);
                            }))
                            .child(tr_str(lang, "+ 上架场景", "+ Publish Scene")),
                    ),
            )
            .into_any_element()
    }

    fn render_right_douyin_rail(
        &self,
        scene: &CodeSceneDto,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let avatar_hex = parse_avatar_hex(scene.author_avatar_color.as_deref());
        let liked = scene.liked_by_me;
        let bookmarked = scene.bookmarked_by_me;
        let has_video = scene.video_url.is_some();
        let is_video = self.state.playback_mode == CodeScenePlaybackMode::Video && has_video;
        let count = self.state.visible_count();
        let idx = self.state.active_index;

        let action_btn = |id: &'static str,
                          icon: IconName,
                          icon_color: u32,
                          bg_rgba: u32,
                          label: String| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id(id)
                        .w(px(44.0))
                        .h(px(44.0))
                        .rounded_full()
                        .bg(rgba(bg_rgba))
                        .hover(|s| s.bg(rgba(0xFFFFFF28)))
                        .border_1()
                        .border_color(rgba(0xFFFFFF1A))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(svg().path(icon.path()).size(px(20.0)).text_color(rgb(icon_color))),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xCBD5E1))
                        .child(label),
                )
        };

        div()
            .id("scenes-douyin-right-rail")
            .w(px(76.0))
            .h_full()
            .flex_shrink_0()
            .py(px(16.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .child(
                // Top: Up/Down vertical Douyin switch pair
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("scenes-switch-prev-btn")
                            .w(px(44.0))
                            .h(px(44.0))
                            .rounded_full()
                            .bg(rgba(0xFFFFFF16))
                            .hover(|s| s.bg(rgba(0xFE2C5544)))
                            .border_1()
                            .border_color(rgba(0xFFFFFF24))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_prev_scene(cx);
                            }))
                            .child(
                                svg()
                                    .path(IconName::ArrowUp.path())
                                    .size(px(19.0))
                                    .text_color(rgb(0xFFFFFF)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x94A3B8))
                            .child(format!("{}/{}", idx + 1, count.max(1))),
                    )
                    .child(
                        div()
                            .id("scenes-switch-next-btn")
                            .w(px(44.0))
                            .h(px(44.0))
                            .rounded_full()
                            .bg(rgba(0xFFFFFF16))
                            .hover(|s| s.bg(rgba(0xFE2C5544)))
                            .border_1()
                            .border_color(rgba(0xFFFFFF24))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_next_scene(cx);
                            }))
                            .child(
                                svg()
                                    .path(IconName::ChevronDown.path())
                                    .size(px(20.0))
                                    .text_color(rgb(0xFFFFFF)),
                            ),
                    ),
            )
            .child(
                // Bottom: Iconic Douyin Creator Avatar + Like + Comment + Collect + Share + Mode
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .w(px(44.0))
                            .h(px(44.0))
                            .rounded_full()
                            .bg(rgb(avatar_hex))
                            .border_2()
                            .border_color(rgb(0xFFFFFF))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(
                                scene
                                    .author_name
                                    .chars()
                                    .next()
                                    .unwrap_or('F')
                                    .to_string(),
                            ),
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
                                format_scene_count(scene.likes_count),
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
                                format_scene_count(scene.comments_count),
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
                                format_scene_count(scene.bookmarks_count),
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
                                0xEF444422,
                                tr_str(lang, "举报", "Report").to_string(),
                            )),
                    )
                    .when(has_video, |el| {
                        el.child(
                            div()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.toggle_playback_mode(cx);
                                    }),
                                )
                                .child(action_btn(
                                    "scenes-action-mode-switch",
                                    IconName::WorkflowFilm,
                                    if is_video { 0x38BDF8 } else { 0x5EEAD4 },
                                    if is_video { 0x38BDF82A } else { 0x25F4EE26 },
                                    if is_video {
                                        tr_str(lang, "视频", "Video").to_string()
                                    } else {
                                        tr_str(lang, "代码", "Code").to_string()
                                    },
                                )),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_bottom_controls_bar(
        &self,
        scene: &CodeSceneDto,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let paused = self.state.is_paused;
        let tags_line: String = scene
            .tags
            .iter()
            .take(5)
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");

        div()
            .id("scenes-bottom-controls-bar")
            .h(px(54.0))
            .w_full()
            .flex_shrink_0()
            .px(px(18.0))
            .bg(rgb(0x0B0C14))
            .border_t_1()
            .border_color(rgba(0xFFFFFF14))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(scene.author_handle.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .text_color(rgb(0x94A3B8))
                            .truncate()
                            .child(format!("{}  {}", scene.title, tags_line)),
                    ),
            )
            .child(
                // Direct live code-scene controls (never obscured by WKWebView!)
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("scenes-ctrl-pause")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xFFFFFF12))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(rgb(0xF8FAFC))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send_scene_command("toggle_pause", cx);
                            }))
                            .child(if paused {
                                tr_str(lang, "▶ 继续", "▶ Play")
                            } else {
                                tr_str(lang, "⏸ 暂停", "⏸ Pause")
                            }),
                    )
                    .child(
                        div()
                            .id("scenes-ctrl-replay")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xFFFFFF12))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(rgb(0xF8FAFC))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send_scene_command("replay", cx);
                            }))
                            .child(tr_str(lang, "↻ 重播", "↻ Replay")),
                    )
                    .child(
                        div()
                            .id("scenes-ctrl-gesture")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(rgba(0x25F4EE1E))
                            .hover(|s| s.bg(rgba(0x25F4EE32)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(rgb(0x5EEAD4))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send_scene_command("gesture", cx);
                            }))
                            .child(tr_str(lang, "✋ 触发互动 (G)", "✋ Gesture (G)")),
                    )
                    .child(
                        div()
                            .id("scenes-ctrl-explore")
                            .px(px(10.0))
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xA855F726))
                            .hover(|s| s.bg(rgba(0xA855F73C)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(rgb(0xE9D5FF))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send_scene_command("explore", cx);
                            }))
                            .child(tr_str(lang, "🧭 自由探索 (E)", "🧭 Explore (E)")),
                    ),
            )
            .into_any_element()
    }

    fn render_vertical_stage(
        &self,
        scene: &CodeSceneDto,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = &self.language_id;
        let show_native = !self.is_stage_occluded();
        let vp = window.viewport_size();
        let vp_h = f32::from(vp.height).max(480.0);
        let vp_w = f32::from(vp.width).max(640.0);
        let avail_h = (vp_h - 52.0 - 54.0 - 28.0).max(320.0);
        let info_w = if self.state.info_panel_visible && vp_w >= 980.0 {
            308.0
        } else {
            0.0
        };
        let avail_w = (vp_w - 52.0 - info_w - 76.0 - 44.0).max(260.0);
        let ratio = match scene.aspect_ratio.as_str() {
            "9:16" => 9.0 / 16.0,
            "1:1" => 1.0,
            "16:9" => 16.0 / 9.0,
            _ => 4.0 / 5.0,
        };
        let mut stage_h = avail_h;
        let mut stage_w = stage_h * ratio;
        if stage_w > avail_w {
            stage_w = avail_w;
            stage_h = (stage_w / ratio).max(240.0);
        }

        let poster_fallback = if scene.slug == SCENE_SLUG_THE_PILOT {
            self.the_pilot_poster_image.clone()
        } else {
            None
        };

        #[cfg(target_os = "macos")]
        let freeze_img = self.wkwebview_freeze_image.clone().or(poster_fallback);
        #[cfg(not(target_os = "macos"))]
        let freeze_img = poster_fallback;

        let entity = cx.entity().clone();

        div()
            .id("scenes-vertical-stage-frame")
            .w(px(stage_w))
            .h(px(stage_h))
            .relative()
            .rounded(px(18.0))
            .overflow_hidden()
            .bg(rgb(0x05060C))
            .border_1()
            .border_color(rgba(0xFFFFFF22))
            .flex()
            .items_center()
            .justify_center()
            .when_some(freeze_img, |el, img_handle| {
                el.child(
                    img(ImageSource::Render(img_handle))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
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
            .when(cfg!(not(target_os = "macos")), |el| {
                if let Some(ref cef_surf) = self.cef_surface {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .size_full()
                            .child(cef_surf.clone()),
                    )
                } else {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .bg(rgba(0x05060CAA))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .p(px(20.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(scene.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0xCBD5E1))
                                    .child(tr_str(
                                        lang,
                                        "正在初始化实时 WebGL2 代码场景引擎...",
                                        "Initializing live WebGL2 code scene runtime...",
                                    )),
                            ),
                    )
                }
            })
            .into_any_element()
    }
}

impl Render for ScenesWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.language_id.clone();
        let active_scene = self.state.active_scene().cloned();
        let vp_w = f32::from(window.viewport_size().width);
        let show_info = self.state.info_panel_visible && vp_w >= 980.0;

        div()
            .id("fabushi-scenes-workspace")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(rgb(0x07080F))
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
                    this.sync_active_scene_to_stage(cx);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .child(self.render_top_cinema_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .map(|row| {
                        let Some(ref scene) = active_scene else {
                            return row.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(10.0))
                                    .p(px(32.0))
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xE2E8F0))
                                            .child(tr_str(
                                                &lang,
                                                "当前分类暂无收藏场景",
                                                "No saved code scenes yet",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("scenes-empty-back-foryou")
                                            .px(px(14.0))
                                            .py(px(8.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(0xFE2C55))
                                            .cursor_pointer()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.select_feed_tab(CodeSceneFeedTab::ForYou, cx);
                                            }))
                                            .child(tr_str(&lang, "返回推荐流", "Back to For You")),
                                    ),
                            );
                        };
                        row.when(show_info, |r| {
                            r.child(render_left_cinema_info_panel(self, scene, cx))
                        })
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .p(px(12.0))
                                .child(self.render_vertical_stage(scene, window, cx)),
                        )
                        .child(self.render_right_douyin_rail(scene, cx))
                    }),
            )
            .when_some(active_scene.as_ref(), |el, scene| {
                el.child(self.render_bottom_controls_bar(scene, cx))
            })
            .when(self.state.comments_drawer_open, |el| {
                if let Some(ref scene) = active_scene {
                    el.child(render_comments_drawer(self, scene, cx))
                } else {
                    el
                }
            })
            .when(self.state.publish_modal_open, |el| {
                el.child(render_publish_scene_modal(self, &self.palette, cx))
            })
    }
}
