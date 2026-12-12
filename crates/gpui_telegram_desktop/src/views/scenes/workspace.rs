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

use crate::components::bots::fapp_host::DesktopFappHost;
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
    PublishTargetMode, SceneInputField, ScenesWorkspaceState, TourPlaybackState,
};

/// Resolved live WebView target for the active swipe item.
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
    #[cfg(target_os = "macos")]
    wkwebview: Option<EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    hosted_wkwebview: Option<EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    hosted_wkwebview_app_id: Option<String>,
    #[cfg(target_os = "macos")]
    hosted_wkwebview_loaded_url: String,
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
            fapp_host: None,
            runtime_server: None,
            runtime_server_starting: false,
            loaded_stage_url: String::new(),
            #[cfg(target_os = "macos")]
            wkwebview: None,
            #[cfg(target_os = "macos")]
            hosted_wkwebview: None,
            #[cfg(target_os = "macos")]
            hosted_wkwebview_app_id: None,
            #[cfg(target_os = "macos")]
            hosted_wkwebview_loaded_url: String::new(),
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
            self.loaded_stage_url.clear();
            #[cfg(target_os = "macos")]
            self.hosted_wkwebview_loaded_url.clear();
            self.sync_active_stage(cx);
            cx.notify();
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

    pub fn on_plugin_installed(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.state.mark_plugin_installed(app_id);
        let is_active = self
            .state
            .active_item()
            .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
            .unwrap_or(false);
        if is_active {
            self.state.stage_error = None;
            self.loaded_stage_url.clear();
            self.sync_active_stage(cx);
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
        if !prefetch_only
            && self
                .state
                .active_item()
                .and_then(|it| it.ui_plugin_app_id().map(|s| s.eq_ignore_ascii_case(app_id)))
                .unwrap_or(false)
        {
            self.state.stage_loading = false;
            self.state.stage_error = Some(err);
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_hidden(true);
            }
        }
        cx.notify();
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
        #[cfg(target_os = "macos")]
        self.hosted_wkwebview_loaded_url.clear();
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
        self.loaded_stage_url.clear();
        #[cfg(target_os = "macos")]
        self.hosted_wkwebview_loaded_url.clear();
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
            && self.active_stage_target().is_some()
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
            let target = self.active_stage_target();
            let show_loopback = !now_occluded
                && self.state.stage_error.is_none()
                && matches!(target, Some(ActiveStageTarget::Loopback(_)));
            let show_hosted = !now_occluded
                && self.state.stage_error.is_none()
                && matches!(target, Some(ActiveStageTarget::HostedWeb { .. }));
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
                    wv.set_hidden(!show_loopback);
                }
            }
            if let Some(ref mut hwv) = self.hosted_wkwebview {
                if now_occluded {
                    if !was_occluded && !hwv.is_hidden() {
                        let _ = hwv.request_bgra_snapshot();
                    }
                    hwv.set_popover_passthrough(popover_passthrough);
                    hwv.set_allow_first_responder(false);
                    hwv.set_hidden(true);
                } else {
                    hwv.set_popover_passthrough(false);
                    hwv.set_hidden(!show_hosted);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (was_occluded, now_occluded, popover_passthrough);
    }

    fn suspend_active_scene_media(&self) {
        self.eval_scene_js(
            "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command('suspend');",
        );
    }

    pub fn hide_native_surfaces(&mut self, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        #[cfg(target_os = "macos")]
        {
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_allow_first_responder(false);
                wv.set_media_playback_suspended(true);
                wv.set_hidden(true);
            }
            if let Some(ref mut hwv) = self.hosted_wkwebview {
                hwv.set_allow_first_responder(false);
                hwv.set_media_playback_suspended(true);
                hwv.set_hidden(true);
            }
        }
        cx.notify();
    }

    pub fn on_panel_shown(&mut self, cx: &mut Context<Self>) {
        self.externally_occluded = false;
        self.ensure_runtime_server_started(cx);
        #[cfg(target_os = "macos")]
        {
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_media_playback_suspended(false);
            }
            if let Some(ref mut hwv) = self.hosted_wkwebview {
                hwv.set_media_playback_suspended(false);
            }
        }
        self.eval_scene_js(
            "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command('resume_view');",
        );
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
                if self.state.is_muted {
                    self.eval_scene_js(
                        "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command('mute');",
                    );
                }
                cx.notify();
            }
            SceneBridgeEventKind::ModeChanged => {
                self.state.interaction_mode = SceneInteractionMode::parse_str(&ev.detail);
                #[cfg(target_os = "macos")]
                {
                    let allow_fr = self.state.interaction_mode == SceneInteractionMode::Explore
                        && !self.is_stage_occluded();
                    if let Some(ref mut wv) = self.wkwebview {
                        wv.set_allow_first_responder(allow_fr);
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
                #[cfg(target_os = "macos")]
                {
                    let allow_fr = self.state.interaction_mode == SceneInteractionMode::Explore
                        && !self.is_stage_occluded();
                    if let Some(ref mut wv) = self.wkwebview {
                        wv.set_allow_first_responder(allow_fr);
                    }
                }
                cx.notify();
            }
            SceneBridgeEventKind::InteractionAutoTakeover => {
                self.state.apply_auto_takeover();
                #[cfg(target_os = "macos")]
                {
                    let allow_fr = !self.is_stage_occluded();
                    if let Some(ref mut wv) = self.wkwebview {
                        wv.set_allow_first_responder(allow_fr);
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

    fn is_fapp_installed_locally(&self, app_id: &str) -> bool {
        self.fapp_host
            .as_ref()
            .is_some_and(|h| h.get_installed(app_id).is_some())
    }

    /// Resolves the live WebView target for the active item:
    /// - Installed `.fapp` UI plugin / 3D world / game -> loopback `LocalSceneRuntimeServer::fapp_entry_url`
    /// - Online `HostedUrl` web app / game -> SSRF-validated public HTTPS `HostedWeb` target
    /// - Registered `CodeScene` -> loopback `LocalSceneRuntimeServer::scene_url`
    fn active_stage_target(&self) -> Option<ActiveStageTarget> {
        use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;

        let item = self.state.active_item()?;
        match &item.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                distribution_kind,
                launch_url,
                installed,
                ..
            } => {
                if *distribution_kind == AppDistributionKind::HostedUrl {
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
                if !(*installed || self.is_fapp_installed_locally(app_id)) {
                    return None;
                }
                Some(ActiveStageTarget::Loopback(srv.fapp_entry_url(
                    app_id,
                    self.state.interaction_mode,
                    item.should_autoplay_tour(),
                )))
            }
            ImmersiveItemPayload::CodeScene(scene) => {
                let srv = self.runtime_server.as_ref()?;
                if !srv.has_dynamic_scene(&scene.slug) {
                    return None;
                }
                let video_mode = self.state.playback_mode == CodeScenePlaybackMode::Video
                    && scene.video_url.is_some();
                Some(ActiveStageTarget::Loopback(srv.scene_url(
                    &scene.slug,
                    video_mode,
                    true,
                    self.state.interaction_mode,
                )))
            }
            ImmersiveItemPayload::Game {
                id,
                app_id,
                launch_url,
                ..
            } => {
                if let Some(aid) = app_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if self.is_fapp_installed_locally(aid) {
                        let srv = self.runtime_server.as_ref()?;
                        return Some(ActiveStageTarget::Loopback(srv.fapp_entry_url(
                            aid,
                            SceneInteractionMode::Explore,
                            false,
                        )));
                    }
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

    /// Returns the live WebView URL when the active item is ready to mount immediately.
    pub fn active_stage_url(&self) -> Option<String> {
        match self.active_stage_target()? {
            ActiveStageTarget::Loopback(u) => Some(u),
            ActiveStageTarget::HostedWeb { url, .. } => Some(url),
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
                local_fapp_path,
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
                } else if !installed && !self.is_fapp_installed_locally(&app_id) {
                    if self.state.downloading_plugin_ids.insert(app_id.clone()) {
                        self.state.stage_loading = true;
                        self.state.stage_error = None;
                        self.state.plugin_download_status.insert(
                            app_id.clone(),
                            tr_str(
                                &self.language_id,
                                "正在按需下载并安全校验互动插件包...",
                                "Downloading & verifying interactive plugin package...",
                            )
                            .to_string(),
                        );
                        cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                            app_id,
                            version,
                            download_url,
                            local_fapp_path,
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
                if !self.is_fapp_installed_locally(&aid)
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

        // Prefetch the next uninstalled `.fapp` (`active_index + 1`) in the background so swiping
        // down feels instantaneous!
        if let Some((next_app_id, next_ver, next_dl, next_local)) = self.state.next_prefetch_plugin()
        {
            if !self.is_fapp_installed_locally(&next_app_id)
                && self
                    .state
                    .downloading_plugin_ids
                    .insert(next_app_id.clone())
            {
                cx.emit(ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                    app_id: next_app_id,
                    version: next_ver,
                    download_url: next_dl,
                    local_fapp_path: next_local,
                    prefetch_only: true,
                });
            }
        }
    }

    pub fn sync_active_stage(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.active_item() else {
            #[cfg(target_os = "macos")]
            {
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_hidden(true);
                }
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_hidden(true);
                }
            }
            return;
        };
        if !item.uses_live_webview() {
            self.state.stage_loading = false;
            #[cfg(target_os = "macos")]
            {
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                }
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_allow_first_responder(false);
                    hwv.set_hidden(true);
                }
            }
            return;
        }

        self.request_active_item_hydration(cx);
        let Some(target) = self.active_stage_target() else {
            // Package is downloading/unpacking or runtime server is starting — keep native WebViews
            // hidden so GPUI renders the honest loading / error card cleanly.
            #[cfg(target_os = "macos")]
            {
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_hidden(true);
                }
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_hidden(true);
                }
            }
            return;
        };

        match target {
            ActiveStageTarget::Loopback(url) => {
                #[cfg(target_os = "macos")]
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_allow_first_responder(false);
                    hwv.set_hidden(true);
                }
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
                                Some("WKWebView rejected loopback runtime URL".to_string());
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.ensure_cef_surface_loaded(&url, cx);
                }
            }
            ActiveStageTarget::HostedWeb { url, .. } => {
                #[cfg(target_os = "macos")]
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                }
                #[cfg(target_os = "macos")]
                {
                    if self.hosted_wkwebview_loaded_url == url && self.state.stage_error.is_none() {
                        return;
                    }
                    self.wkwebview_freeze_image = None;
                    self.state.scene_ready = false;
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                    // Actual `hosted_wkwebview` attachment & URL load occurs inside
                    // `sync_native_wkwebview` with the active Window handle.
                }
                #[cfg(not(target_os = "macos"))]
                {
                    if self.loaded_stage_url == url && self.state.stage_error.is_none() {
                        return;
                    }
                    self.loaded_stage_url = url.clone();
                    self.state.scene_ready = false;
                    self.state.stage_loading = true;
                    self.state.stage_error = None;
                    self.ensure_cef_surface_loaded(&url, cx);
                }
            }
        }
    }

    /// Reloads the active live stage (whether `.fapp` plugin, `HostedUrl` web game, or `CodeScene`).
    pub fn reload_active_stage(&mut self, cx: &mut Context<Self>) {
        self.state.stage_error = None;
        self.state.scene_ready = false;
        self.state.stage_loading = true;
        self.loaded_stage_url.clear();
        #[cfg(target_os = "macos")]
        self.hosted_wkwebview_loaded_url.clear();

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

    pub fn reload_active_code_scene(&mut self, cx: &mut Context<Self>) {
        self.reload_active_stage(cx);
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
        let target = if show_native {
            self.active_stage_target()
        } else {
            None
        };
        let popover_passthrough = self.popover_passthrough;

        match target {
            Some(ActiveStageTarget::HostedWeb {
                app_id,
                url,
                origin,
            }) => {
                // Hide loopback WebView whenever an origin-isolated HostedUrl web game is active.
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_allow_first_responder(false);
                    wv.sync_bounds(bounds, false);
                }
                let needs_recreate = self.hosted_wkwebview.is_none()
                    || self.hosted_wkwebview_app_id.as_deref() != Some(app_id.as_str());
                if needs_recreate {
                    if let Some(mut old) = self.hosted_wkwebview.take() {
                        old.set_allow_first_responder(false);
                        old.set_hidden(true);
                        old.destroy();
                    }
                    self.hosted_wkwebview_app_id = None;
                    self.hosted_wkwebview_loaded_url.clear();
                    let cfg = WkWebViewConfig::hosted_web_isolated(
                        app_id.as_str(),
                        None,
                        vec![origin],
                        false,
                    );
                    if let Some((mut hwv, mut wakeup_rx)) =
                        EmbeddedWkWebView::attach_with_config(window, cfg)
                    {
                        if hwv.load_url(&url) {
                            self.hosted_wkwebview_loaded_url = url.clone();
                        }
                        self.hosted_wkwebview_app_id = Some(app_id);
                        self.hosted_wkwebview = Some(hwv);
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            while wakeup_rx.recv().await.is_some() {
                                let alive = weak
                                    .update(app, |this, cx| {
                                        let (events, snap_opt) =
                                            if let Some(ref hwv) = this.hosted_wkwebview {
                                                (
                                                    hwv.drain_webview_events(),
                                                    hwv.take_pending_bgra_snapshot(),
                                                )
                                            } else {
                                                (Vec::new(), None)
                                            };
                                        for ev in events {
                                            this.handle_hosted_wkwebview_event(ev);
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
                let mut load_failed = false;
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    if self.hosted_wkwebview_loaded_url != url {
                        if hwv.load_url(&url) {
                            self.hosted_wkwebview_loaded_url = url;
                            self.state.stage_loading = true;
                            self.state.stage_error = None;
                        } else {
                            load_failed = true;
                        }
                    }
                    hwv.set_popover_passthrough(popover_passthrough);
                    hwv.sync_bounds(bounds, !load_failed);
                    hwv.set_allow_first_responder(!load_failed);
                }
                if load_failed {
                    self.state.stage_loading = false;
                    self.state.stage_error =
                        Some("WKWebView failed to load online web app URL".to_string());
                }
            }
            Some(ActiveStageTarget::Loopback(url)) => {
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_allow_first_responder(false);
                    hwv.sync_bounds(bounds, false);
                }
                if self.wkwebview.is_none() {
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
                        if wv.load_url(&url) {
                            self.loaded_stage_url = url.clone();
                        }
                        self.wkwebview = Some(wv);
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            while wakeup_rx.recv().await.is_some() {
                                let alive = weak
                                    .update(app, |this, cx| {
                                        let (events, snap_opt) =
                                            if let Some(ref wv) = this.wkwebview {
                                                (
                                                    wv.drain_webview_events(),
                                                    wv.take_pending_bgra_snapshot(),
                                                )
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
                let allow_first_responder =
                    self.state.interaction_mode == SceneInteractionMode::Explore;
                let mut load_failed = false;
                if let Some(ref mut wv) = self.wkwebview {
                    if self.loaded_stage_url != url {
                        if wv.load_url(&url) {
                            self.loaded_stage_url = url;
                            self.state.stage_loading = true;
                            self.state.stage_error = None;
                        } else {
                            load_failed = true;
                        }
                    }
                    wv.set_popover_passthrough(popover_passthrough);
                    wv.sync_bounds(bounds, !load_failed);
                    wv.set_allow_first_responder(allow_first_responder && !load_failed);
                }
                if load_failed {
                    self.state.stage_loading = false;
                    self.state.stage_error = Some("WKWebView failed to load scene URL".to_string());
                }
            }
            None => {
                if let Some(ref mut wv) = self.wkwebview {
                    wv.set_allow_first_responder(false);
                    wv.sync_bounds(bounds, false);
                }
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_allow_first_responder(false);
                    hwv.sync_bounds(bounds, false);
                }
            }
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

    #[cfg(target_os = "macos")]
    fn handle_hosted_wkwebview_event(&mut self, ev: WkWebViewEvent) {
        match ev {
            WkWebViewEvent::LoadingChanged { is_loading } => {
                self.state.stage_loading = is_loading;
                if !is_loading {
                    self.state.scene_ready = true;
                }
            }
            WkWebViewEvent::NavigationFailed { error, .. } => {
                self.state.stage_loading = false;
                self.state.stage_error = Some(error);
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_hidden(true);
                }
            }
            WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                self.state.stage_loading = false;
                self.state.stage_error = Some(reason);
                if let Some(ref mut hwv) = self.hosted_wkwebview {
                    hwv.set_hidden(true);
                }
            }
            _ => {}
        }
    }

    /// Evaluates JS in the active loopback scene WebView on both macOS (`WKWebView`) and
    /// Linux/Windows (`CefEngineHost::send_cdp_async("Runtime.evaluate", ...)`).
    fn eval_scene_js(&self, js: &str) {
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.wkwebview {
            wv.evaluate_js(js);
        }
        #[cfg(not(target_os = "macos"))]
        if let (Some(host), Some(tid)) = (self.cef_host.clone(), self.cef_tab_id) {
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
    }

    // -------------------------------------------------------------------------
    // User Actions, Tour Controls & Navigation
    // -------------------------------------------------------------------------

    pub fn close_to_moments(&mut self, cx: &mut Context<Self>) {
        self.hide_native_surfaces(cx);
        cx.emit(ScenesWorkspaceEvent::CloseToMoments);
    }

    pub fn go_next_item(&mut self, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        if self.state.step_next() {
            self.loaded_stage_url.clear();
            #[cfg(target_os = "macos")]
            self.hosted_wkwebview_loaded_url.clear();
            self.sync_active_stage(cx);
            cx.notify();
        }
    }

    pub fn go_prev_item(&mut self, cx: &mut Context<Self>) {
        self.suspend_active_scene_media();
        if self.state.step_prev() {
            self.loaded_stage_url.clear();
            #[cfg(target_os = "macos")]
            self.hosted_wkwebview_loaded_url.clear();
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

    /// Pauses any active guided camera tour and hands full mouse/wheel/keyboard interaction over
    /// to the 3D scene or plugin.
    pub fn pause_tour_and_interact(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = SceneInteractionMode::Explore;
        self.state.tour_state = TourPlaybackState::Interactive;
        self.state.is_paused = false;
        #[cfg(target_os = "macos")]
        {
            let allow_fr = !self.is_stage_occluded();
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_allow_first_responder(allow_fr);
            }
        }
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){window.__FABUSHI_SCENE_HOST__.command('tour_pause');window.__FABUSHI_SCENE_HOST__.setInteractionMode('explore');}",
        );
        cx.notify();
    }

    /// Resumes the guided camera tour and returns to swipe-friendly `Browse` mode.
    pub fn resume_tour(&mut self, cx: &mut Context<Self>) {
        self.state.interaction_mode = SceneInteractionMode::Browse;
        self.state.tour_state = TourPlaybackState::Playing;
        self.state.is_paused = false;
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_allow_first_responder(false);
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
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.wkwebview {
            wv.set_allow_first_responder(false);
        }
        self.eval_scene_js(
            "if(window.__FABUSHI_SCENE_HOST__){window.__FABUSHI_SCENE_HOST__.setInteractionMode('browse');window.__FABUSHI_SCENE_HOST__.command('tour_restart');}",
        );
        cx.notify();
    }

    /// Toggles WebAudio mute across the active live stage.
    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.state.is_muted = !self.state.is_muted;
        let cmd = if self.state.is_muted { "mute" } else { "unmute" };
        self.eval_scene_js(&format!(
            "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.command('{cmd}');"
        ));
        cx.notify();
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
        #[cfg(target_os = "macos")]
        {
            let allow_fr = self.state.interaction_mode == SceneInteractionMode::Explore
                && !self.is_stage_occluded();
            if let Some(ref mut wv) = self.wkwebview {
                wv.set_allow_first_responder(allow_fr);
            }
        }
        self.eval_scene_js(&format!(
            "window.__FABUSHI_SCENE_HOST__ && window.__FABUSHI_SCENE_HOST__.setInteractionMode('{mode_str}');"
        ));
        cx.notify();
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
        let active_item = self.state.active_item();
        let visible_count = self.state.visible_count();
        let active_idx = self.state.active_index;

        let (icon_str, title_str, kind_badge) = if let Some(ref item) = active_item {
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
            .h(px(44.0))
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
                // Left: Current plugin emoji + title + interactive asset kind pill (no category bar!)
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
                // Right: Item counter + compact + 发布 button
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(visible_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(8.5))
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

    fn render_live_stage(&self, item: &ImmersiveFeedItem, cx: &mut Context<Self>) -> AnyElement {
        let show_native = self.should_display_native_webview();
        let has_ready_url = self.active_stage_target().is_some();
        let stage_error = self.state.stage_error.clone();
        let download_hint = item
            .ui_plugin_app_id()
            .and_then(|aid| self.state.plugin_download_status.get(aid))
            .cloned();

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
                            &item.title,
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
                    this.suspend_active_scene_media();
                    this.loaded_stage_url.clear();
                    #[cfg(target_os = "macos")]
                    this.hosted_wkwebview_loaded_url.clear();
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
