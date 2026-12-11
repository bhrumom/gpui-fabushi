//! Global 3-State Floating Dock (`悬浮按钮 -> 悬浮横条 -> 完整播放/阅读/游戏界面`).
//!
//! Persists globally across ALL `AppShell` workspace panels (`Chats`, `Community`, `ContentHub`,
//! `Browser`, `OpenBot`, `Settings`) so Music playback, Book reading, and MiniApp/Legacy Games
//! never vanish when switching tabs or workspaces.

use std::sync::Arc;

use fabushi_harness::apps::InstalledAppStatus;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_media::media::audio::{MusicPlaybackState, MusicRepeatMode};
use gpui_telegram_proto::creations::{
    BookRichBlock, CoverArtwork, MusicUserState, UpsertCreationStateRequest, UserCreationDto,
};
use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;

use crate::components::bots::bot_attach_web_view::MiniAppPresentationMode;
use crate::components::bots::fapp_host::{DesktopFappHost, DesktopFappInstallResult};
use crate::components::bots::fapp_host_sync::DesktopFappSyncCoordinator;
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon};
use crate::views::app_shell::shell_fapp_host::catalog_item_to_hosted_manifest;
use crate::views::app_shell::shell_state::{
    FloatingGameTarget, GlobalFloatingDockMode, GlobalFloatingDockState, GlobalFloatingMediaKind,
};
use crate::views::content_hub::apple_primitives::{
    cover_artwork_box, format_duration_ms, parse_hex_color,
};
use crate::views::content_hub::{
    BookReaderFontFamily, BookReaderTheme, CardFaceState, GameInput, GameRuntimeState, GameStatus,
};
use crate::views::shell::AppShell;

const MUSIC_GREEN: u32 = 0x07C160;
const BOOK_AMBER: u32 = 0xD97706;
const GAME_INDIGO: u32 = 0x6366F1;
const PROGRESS_SCRUB_SEGMENTS: usize = 40;

/// Target tab-page surface hosting the 3-State Floating Dock (never the window root or left rail).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatingDockHostSurface {
    /// Inside `#app-shell-unified-openbot-sidepanel` (tabbed right area where `动态` lives).
    UnifiedSidePanel,
    /// Inside `#app-shell-chat-column` when in `Chats` with the right tabbed panel closed.
    ChatColumn,
    /// Inside `#app-shell-workspace-card` for standalone `Community`/`动态`, `ContentHub`,
    /// `Browser`, `Scenes`, `OpenBot`, etc.
    WorkspaceCard,
}

/// Resolves which tab-page container hosts the 3-State Floating Dock so it always renders
/// inside the active content tab page and never overlaps the left nav rail or chat list.
pub fn resolve_floating_dock_host_surface(
    show_chat_sidebar: bool,
    show_side_panel_pane: bool,
    has_unified_side_panel: bool,
    show_chat_pane: bool,
) -> FloatingDockHostSurface {
    if show_chat_sidebar && show_side_panel_pane && has_unified_side_panel {
        FloatingDockHostSurface::UnifiedSidePanel
    } else if show_chat_sidebar && show_chat_pane {
        FloatingDockHostSurface::ChatColumn
    } else {
        FloatingDockHostSurface::WorkspaceCard
    }
}

/// Responsive layout metrics for rendering the 3-State Floating Dock inside its tab-page host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingDockLayoutMetrics {
    pub host_width_px: f32,
    pub bottom_inset_px: f32,
    pub compact_full_view: bool,
    pub bar_max_width_px: f32,
}

/// Computes tab-page-scoped bottom clearance and responsive sizing for Stage 1 (FAB),
/// Stage 2 (horizontal pill bar), and Stage 3 (full standard player).
pub fn compute_floating_dock_layout_metrics(
    host_width_px: f32,
    avoid_bottom_bot_dock: bool,
) -> FloatingDockLayoutMetrics {
    let safe_w = if host_width_px.is_finite() && host_width_px > 0.0 {
        host_width_px
    } else {
        0.0
    };
    let bottom_inset_px = if avoid_bottom_bot_dock { 84.0 } else { 18.0 };
    let compact_full_view = safe_w > 0.0 && safe_w < 460.0;
    let bar_max_width_px = if safe_w > 0.0 {
        (safe_w - 24.0).clamp(260.0, 520.0)
    } else {
        420.0
    };
    FloatingDockLayoutMetrics {
        host_width_px: safe_w,
        bottom_inset_px,
        compact_full_view,
        bar_max_width_px,
    }
}

impl AppShell {
    /// Synchronizes host flags whenever the Global Floating Dock changes mode or active session:
    /// suppresses duplicate bottom music bar / inline reader takeover in `ContentHubWorkspace`,
    /// hides the native game WKWebView unless `FullView` for Game is active, and pushes live
    /// active-session indicators into `CommunityWorkspace` Moments tabs.
    pub fn sync_floating_dock_host_flags(&mut self, cx: &mut Context<Self>) {
        let dock_visible = self.overlays.floating_dock.is_visible();
        let game_full_view_active = self.overlays.floating_dock.is_full_view()
            && self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Game);

        self.content_hub.update(cx, |h, hcx| {
            if h.suppress_embedded_music_bar != dock_visible {
                h.suppress_embedded_music_bar = dock_visible;
                hcx.notify();
            }
        });

        if !game_full_view_active {
            if let Some(ref wv) = self.overlays.floating_dock.game_webview {
                wv.update(cx, |w, wcx| {
                    w.hide_native_webview();
                    w.focused_input = None;
                    wcx.notify();
                });
            }
        }

        self.sync_moments_active_media_status(cx);
    }

    /// Transitions State 1 (`EdgeButton`) -> State 2 (`ExpandedBar`).
    pub fn floating_dock_expand_bar(&mut self, cx: &mut Context<Self>) {
        if self.overlays.floating_dock.expand_from_edge() {
            cx.notify();
        }
    }

    /// Transitions State 1/2 (`EdgeButton`/`ExpandedBar`) -> State 3 (`FullView`).
    pub fn floating_dock_open_full_view(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.floating_dock.open_full_view()
            && !self.overlays.floating_dock.is_full_view()
        {
            return;
        }
        self.occlude_browser_for_overlay(cx);
        self.occlude_community_for_overlay(cx);
        if self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Game) {
            self.ensure_floating_dock_game_runtime_ready(cx);
        }
        self.sync_floating_dock_host_flags(cx);
        cx.notify();
    }

    /// Folds State 3 (`FullView`) or State 2 (`ExpandedBar`) back to State 1 (`EdgeButton`),
    /// keeping Music playing, saving Book reading progress, and preserving Game state.
    pub fn floating_dock_collapse_to_edge(&mut self, cx: &mut Context<Self>) {
        match self.overlays.floating_dock.kind {
            Some(GlobalFloatingMediaKind::Book) => {
                self.persist_active_book_reader_progress(cx);
            }
            Some(GlobalFloatingMediaKind::Game) => {
                // Pause legacy real-time ticks while collapsed so player doesn't die off-screen.
                self.content_hub_state.bump_game_tick_gen();
                if let Some(ref wv) = self.overlays.floating_dock.game_webview {
                    wv.update(cx, |w, wcx| {
                        w.hide_native_webview();
                        w.focused_input = None;
                        wcx.notify();
                    });
                }
            }
            _ => {}
        }
        if self.overlays.floating_dock.collapse_to_edge() {
            self.sync_floating_dock_host_flags(cx);
            cx.notify();
        }
    }

    /// Folds State 3 (`FullView`) back to State 2 (`ExpandedBar`), keeping Music playing,
    /// saving Book reading progress, and hiding any live Game WebView.
    pub fn floating_dock_collapse_to_bar(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.floating_dock.is_full_view() {
            return;
        }
        match self.overlays.floating_dock.kind {
            Some(GlobalFloatingMediaKind::Book) => {
                self.persist_active_book_reader_progress(cx);
            }
            Some(GlobalFloatingMediaKind::Game) => {
                self.content_hub_state.bump_game_tick_gen();
                if let Some(ref wv) = self.overlays.floating_dock.game_webview {
                    wv.update(cx, |w, wcx| {
                        w.hide_native_webview();
                        w.focused_input = None;
                        wcx.notify();
                    });
                }
            }
            _ => {}
        }
        self.overlays.floating_dock.mode = GlobalFloatingDockMode::ExpandedBar;
        self.sync_floating_dock_host_flags(cx);
        cx.notify();
    }

    /// Handles `Escape` key for the Global Floating Dock (`FullView -> EdgeButton`,
    /// `ExpandedBar -> EdgeButton`). Returns `true` when consumed.
    pub fn floating_dock_handle_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.overlays.floating_dock.is_full_view()
            || self.overlays.floating_dock.is_expanded_bar()
        {
            self.floating_dock_collapse_to_edge(cx);
            true
        } else {
            false
        }
    }

    /// Stops/saves the active session and hides the Global Floating Dock (`-> Hidden`).
    pub fn floating_dock_close_session(&mut self, cx: &mut Context<Self>) {
        match self.overlays.floating_dock.kind {
            Some(GlobalFloatingMediaKind::Music) => {
                self.content_hub_state.bump_music_tick_gen();
                self.content_hub.update(cx, |h, hcx| {
                    h.music_engine.stop();
                    h.music_now_playing_creation_id = None;
                    hcx.notify();
                });
            }
            Some(GlobalFloatingMediaKind::Book) => {
                self.persist_active_book_reader_progress(cx);
                self.content_hub.update(cx, |h, hcx| {
                    h.book_reader = None;
                    hcx.notify();
                });
            }
            Some(GlobalFloatingMediaKind::Game) => {
                self.content_hub_state.bump_game_tick_gen();
                let save_req = self.content_hub.update(cx, |h, hcx| {
                    let req = h
                        .active_game
                        .as_ref()
                        .map(|g| (g.creation_id.clone(), g.to_upsert_state_request()));
                    h.active_game = None;
                    hcx.notify();
                    req
                });
                if let Some((cid, req)) = save_req {
                    self.upsert_creation_state_fenced(cid, req, cx);
                }
            }
            None => {}
        }

        if let Some(wv) = self.overlays.floating_dock.dismiss() {
            wv.update(cx, |w, _| w.close());
        }
        self.sync_floating_dock_host_flags(cx);
        cx.notify();
    }

    /// Persists active `BookReaderState` progress/bookmarks to cloud & local cache.
    pub fn persist_active_book_reader_progress(&mut self, cx: &mut Context<Self>) {
        let req_opt = self
            .content_hub
            .read(cx)
            .book_reader
            .as_ref()
            .map(|r| (r.creation_id.clone(), r.to_upsert_state_request()));
        if let Some((cid, req)) = req_opt {
            self.upsert_creation_state_fenced(cid, req, cx);
        }
    }

    /// Syncs the Global Floating Dock metadata from the currently loaded `MusicTransportEngine`
    /// track and displays the dock in `open_mode` (typically `EdgeButton` on initial play).
    pub fn activate_floating_music_from_hub(
        &mut self,
        open_mode: GlobalFloatingDockMode,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let (track_opt, cid_opt, is_playing, cover) = {
            let h = self.content_hub.read(cx);
            let tr = h.music_engine.current_track().cloned();
            let cid = tr
                .as_ref()
                .and_then(|t| t.creation_id.clone())
                .or_else(|| h.music_now_playing_creation_id.clone());
            let playing = h.music_engine.state() == MusicPlaybackState::Playing;
            let cov = resolve_cover_artwork_for_creation(
                h,
                cid.as_deref(),
                GlobalFloatingMediaKind::Music,
            );
            (tr, cid, playing, cov)
        };
        let Some(track) = track_opt else {
            return;
        };
        let item_id = cid_opt.unwrap_or_else(|| track.track_id.clone());
        let subtitle = if !track.artist.trim().is_empty() && !track.album.trim().is_empty() {
            format!("{} · {}", track.artist, track.album)
        } else if !track.artist.trim().is_empty() {
            track.artist.clone()
        } else {
            tr_str(&lang, "音乐", "Music").to_string()
        };
        let cover_img = cover
            .media_file_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| self.client.http_client.media_stream_url(fid))
            .or_else(|| cover.thumbnail_data_url.clone());

        self.overlays.floating_dock.activate_session(
            GlobalFloatingMediaKind::Music,
            item_id,
            Some(track.track_id.clone()),
            track.title.clone(),
            subtitle,
            if cover.icon_emoji.trim().is_empty() {
                "♪".to_string()
            } else {
                cover.icon_emoji
            },
            cover.gradient_start_hex,
            cover.gradient_end_hex,
            cover.accent_hex,
            cover_img,
            open_mode,
        );
        self.overlays.floating_dock.is_playing_or_active = is_playing;
        self.sync_floating_dock_host_flags(cx);
        self.sync_music_playback_loop(cx);
        cx.notify();
    }

    /// Refreshes title/track/playing state on the Global Floating Dock during music playback ticks.
    pub fn refresh_floating_music_metadata_from_hub(&mut self, cx: &mut Context<Self>) {
        if self.overlays.floating_dock.kind != Some(GlobalFloatingMediaKind::Music) {
            return;
        }
        let (track_opt, is_playing) = {
            let h = self.content_hub.read(cx);
            (
                h.music_engine.current_track().cloned(),
                h.music_engine.state() == MusicPlaybackState::Playing,
            )
        };
        if let Some(tr) = track_opt {
            self.overlays.floating_dock.title = tr.title;
            if !tr.artist.trim().is_empty() {
                self.overlays.floating_dock.subtitle = if !tr.album.trim().is_empty() {
                    format!("{} · {}", tr.artist, tr.album)
                } else {
                    tr.artist
                };
            }
            if let Some(cid) = tr.creation_id {
                self.overlays.floating_dock.active_item_id = Some(cid);
            }
            self.overlays.floating_dock.active_track_id = Some(tr.track_id);
        }
        self.overlays.floating_dock.is_playing_or_active = is_playing;
        self.sync_moments_active_media_status(cx);
    }

    /// Initializes/resumes a Book reading session and activates the Global Floating Dock.
    pub fn activate_floating_book_session(
        &mut self,
        creation: &UserCreationDto,
        open_mode: GlobalFloatingDockMode,
        cx: &mut Context<Self>,
    ) -> bool {
        let already_loaded = self
            .content_hub
            .read(cx)
            .book_reader
            .as_ref()
            .is_some_and(|r| r.creation_id == creation.creation_id);
        let opened = if already_loaded {
            true
        } else {
            self.content_hub.update(cx, |h, hcx| {
                let ok = h.open_book_reader_for_creation(creation);
                if ok {
                    hcx.notify();
                }
                ok
            })
        };
        if !opened {
            return false;
        }
        let (title, subtitle, cover_img) = {
            let h = self.content_hub.read(cx);
            let reader = h.book_reader.as_ref();
            let author = reader
                .map(|r| r.author.clone())
                .filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| creation.author_display_name.clone());
            let pct = reader
                .map(|r| r.progress_percent().round() as u8)
                .unwrap_or(0);
            let subtitle = format!("{author} · {pct}%");
            let img = creation
                .cover
                .media_file_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|fid| self.client.http_client.media_stream_url(fid))
                .or_else(|| creation.cover.thumbnail_data_url.clone());
            (creation.title.clone(), subtitle, img)
        };

        self.overlays.floating_dock.activate_session(
            GlobalFloatingMediaKind::Book,
            creation.creation_id.clone(),
            None,
            title,
            subtitle,
            if creation.cover.icon_emoji.trim().is_empty() {
                "📖".to_string()
            } else {
                creation.cover.icon_emoji.clone()
            },
            creation.cover.gradient_start_hex.clone(),
            creation.cover.gradient_end_hex.clone(),
            creation.cover.accent_hex.clone(),
            cover_img,
            open_mode,
        );
        if open_mode == GlobalFloatingDockMode::FullView {
            self.occlude_browser_for_overlay(cx);
            self.occlude_community_for_overlay(cx);
        }
        self.persist_active_book_reader_progress(cx);
        self.sync_floating_dock_host_flags(cx);
        cx.notify();
        true
    }

    /// Registers a Game (MiniApp `.fapp`/`hostedUrl`/online OR legacy `CreationKind::Game`)
    /// into the Global Floating Dock in `open_mode` (`EdgeButton` on initial launch, or `FullView`).
    #[allow(clippy::too_many_arguments)]
    pub fn activate_floating_game_session(
        &mut self,
        item_id: String,
        title: String,
        subtitle: String,
        cover_emoji: String,
        cover_start_hex: String,
        cover_end_hex: String,
        cover_accent_hex: String,
        cover_image_url: Option<String>,
        target: FloatingGameTarget,
        open_mode: GlobalFloatingDockMode,
        cx: &mut Context<Self>,
    ) {
        let same_game = self
            .overlays
            .floating_dock
            .is_same_active_session(GlobalFloatingMediaKind::Game, &item_id);
        if !same_game {
            if let Some(prev_wv) = self.overlays.floating_dock.game_webview.take() {
                prev_wv.update(cx, |w, _| w.close());
            }
            self.overlays.floating_dock.game_webview_loaded_id = None;
            self.overlays.floating_dock.game_status_notice = None;
        }
        self.overlays.floating_dock.activate_session(
            GlobalFloatingMediaKind::Game,
            item_id,
            None,
            title,
            subtitle,
            if cover_emoji.trim().is_empty() {
                "🎮".to_string()
            } else {
                cover_emoji
            },
            cover_start_hex,
            cover_end_hex,
            cover_accent_hex,
            cover_image_url,
            open_mode,
        );
        self.overlays.floating_dock.game_target = Some(target);
        if open_mode == GlobalFloatingDockMode::FullView {
            self.occlude_browser_for_overlay(cx);
            self.occlude_community_for_overlay(cx);
            self.ensure_floating_dock_game_runtime_ready(cx);
        }
        self.sync_floating_dock_host_flags(cx);
        cx.notify();
    }

    /// Ensures the active Game session in `FullView` has its MiniApp WebView or legacy
    /// `ActiveGameSession` initialized and running.
    pub fn ensure_floating_dock_game_runtime_ready(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.overlays.floating_dock.game_target.clone() else {
            return;
        };
        let lang = self.active_lang_id().to_string();
        match target {
            FloatingGameTarget::InstalledFapp { app_id, .. } => {
                if self
                    .overlays
                    .floating_dock
                    .game_webview_loaded_id
                    .as_deref()
                    == Some(app_id.as_str())
                    && self.overlays.floating_dock.game_webview.is_some()
                {
                    if let Some(ref wv) = self.overlays.floating_dock.game_webview {
                        wv.update(cx, |w, wcx| {
                            w.is_open = true;
                            w.disclaimer_accepted = true;
                            wcx.notify();
                        });
                    }
                    return;
                }
                let host = self.ensure_fapp_host();
                if host.get_installed(&app_id).is_none()
                    && host.get_hosted_installed(&app_id).is_some()
                {
                    if let Ok(plan) = host.prepare_hosted_launch(&app_id) {
                        let wv = self
                            .spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
                        wv.update(cx, |w, wcx| {
                            w.load_hosted_url_plan(&plan);
                            w.is_open = true;
                            w.disclaimer_accepted = true;
                            wcx.notify();
                        });
                        if let Some(prev) = self.overlays.floating_dock.game_webview.replace(wv) {
                            prev.update(cx, |w, _| w.close());
                        }
                        self.overlays.floating_dock.game_webview_loaded_id = Some(app_id);
                        self.overlays.floating_dock.game_status_notice = None;
                        return;
                    }
                }
                let wv = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
                let load_res = wv.update(cx, |w, wcx| {
                    let res = w.load_fapp_offline(Arc::clone(&host), &app_id);
                    if res.is_ok() {
                        w.is_open = true;
                        w.disclaimer_accepted = true;
                    }
                    wcx.notify();
                    res
                });
                match load_res {
                    Ok(_) => {
                        if let Some(prev) = self.overlays.floating_dock.game_webview.replace(wv) {
                            prev.update(cx, |w, _| w.close());
                        }
                        self.overlays.floating_dock.game_webview_loaded_id = Some(app_id);
                        self.overlays.floating_dock.game_status_notice = None;
                    }
                    Err(err) => {
                        wv.update(cx, |w, _| w.close());
                        self.overlays.floating_dock.game_status_notice = Some(format!(
                            "{}: {err}",
                            tr_str(&lang, "无法加载游戏小程序", "Failed to load game MiniApp")
                        ));
                    }
                }
            }
            FloatingGameTarget::HostedUrl { app_id, .. } => {
                if self
                    .overlays
                    .floating_dock
                    .game_webview_loaded_id
                    .as_deref()
                    == Some(app_id.as_str())
                    && self.overlays.floating_dock.game_webview.is_some()
                {
                    if let Some(ref wv) = self.overlays.floating_dock.game_webview {
                        wv.update(cx, |w, wcx| {
                            w.is_open = true;
                            w.disclaimer_accepted = true;
                            wcx.notify();
                        });
                    }
                    return;
                }
                let host = self.ensure_fapp_host();
                let plan_res = host
                    .prepare_hosted_launch(&app_id)
                    .map_err(|e| e.to_string())
                    .or_else(|_| {
                        let item_opt = self
                            .content_hub
                            .read(cx)
                            .available_fapp_catalog()
                            .into_iter()
                            .find(|it| it.id == app_id);
                        let Some(item) = item_opt else {
                            return Err("Hosted game app manifest not found".to_string());
                        };
                        let manifest = catalog_item_to_hosted_manifest(&item)?;
                        DesktopFappHost::build_hosted_launch_plan_from_manifest(&manifest)
                    });
                match plan_res {
                    Ok(plan) => {
                        let wv = self
                            .spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
                        wv.update(cx, |w, wcx| {
                            w.load_hosted_url_plan(&plan);
                            w.is_open = true;
                            w.disclaimer_accepted = true;
                            wcx.notify();
                        });
                        if let Some(prev) = self.overlays.floating_dock.game_webview.replace(wv) {
                            prev.update(cx, |w, _| w.close());
                        }
                        self.overlays.floating_dock.game_webview_loaded_id = Some(app_id);
                        self.overlays.floating_dock.game_status_notice = None;
                    }
                    Err(err) => {
                        self.overlays.floating_dock.game_status_notice = Some(format!(
                            "{}: {err}",
                            tr_str(&lang, "无法打开网页游戏", "Failed to open hosted game")
                        ));
                    }
                }
            }
            FloatingGameTarget::RemoteStoreApp {
                app_id,
                version,
                is_hosted_url,
                launch_url,
            } => {
                if is_hosted_url {
                    let resolved_url = launch_url.unwrap_or_default();
                    self.overlays.floating_dock.game_target = Some(FloatingGameTarget::HostedUrl {
                        app_id,
                        launch_url: resolved_url,
                    });
                    self.ensure_floating_dock_game_runtime_ready(cx);
                    return;
                }
                let host = self.ensure_fapp_host();
                let already_ready = host.get_installed(&app_id).is_some_and(|rec| {
                    rec.status == InstalledAppStatus::Active
                        && (version.trim().is_empty() || rec.version == version)
                });
                if already_ready {
                    self.overlays.floating_dock.game_target =
                        Some(FloatingGameTarget::InstalledFapp {
                            app_id,
                            version: (!version.trim().is_empty()).then_some(version),
                        });
                    self.ensure_floating_dock_game_runtime_ready(cx);
                    return;
                }
                self.overlays.floating_dock.game_status_notice = Some(
                    tr_str(
                        &lang,
                        "正在下载并安装游戏小程序…",
                        "Downloading and installing game MiniApp…",
                    )
                    .to_string(),
                );
                let client = Arc::clone(&self.client);
                let coordinator = DesktopFappSyncCoordinator::new(host);
                let target_app_id = app_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = coordinator
                        .download_and_install_via_client(&client, &app_id, &version, false)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        match res {
                            Ok(DesktopFappInstallResult::Installed(outcome)) => {
                                shell.miniapps.pending_fapp_permission_diff = None;
                                shell.sync_fapp_contributions(cx);
                                shell.sync_moments_vertical_snapshots(cx);
                                if shell.overlays.floating_dock.active_item_id.as_deref()
                                    == Some(target_app_id.as_str())
                                {
                                    shell.overlays.floating_dock.game_target =
                                        Some(FloatingGameTarget::InstalledFapp {
                                            app_id: outcome.record.app_id,
                                            version: Some(outcome.record.version),
                                        });
                                    shell.overlays.floating_dock.game_status_notice = None;
                                    if shell.overlays.floating_dock.is_full_view() {
                                        shell.ensure_floating_dock_game_runtime_ready(cx);
                                    }
                                }
                            }
                            Ok(DesktopFappInstallResult::PendingPermissionDiff(gate)) => {
                                shell.miniapps.pending_fapp_permission_diff = Some(gate);
                                shell.overlays.floating_dock.game_status_notice = Some(
                                    tr_str(
                                        &lang,
                                        "请在弹窗中确认权限变更后继续",
                                        "Please approve the permission prompt to continue",
                                    )
                                    .to_string(),
                                );
                            }
                            Err(err) => {
                                shell.overlays.floating_dock.game_status_notice = Some(format!(
                                    "{}: {err}",
                                    tr_str(&lang, "安装失败", "Install failed")
                                ));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            FloatingGameTarget::OnlineMiniApp {
                bot_username,
                short_name,
                web_url,
            } => {
                // Keep the Global Floating Dock in EdgeButton so user can jump back or close cleanly,
                // while opening the hosted online MiniApp through the canonical runner.
                self.overlays.floating_dock.collapse_to_edge();
                if let Some(url) = web_url.filter(|u| !u.trim().is_empty()) {
                    self.launch_miniapp_with_url(
                        &bot_username,
                        &short_name,
                        None,
                        MiniAppLaunchMode::DirectLink,
                        None,
                        Some(url),
                        cx,
                    );
                } else {
                    self.launch_miniapp(
                        &bot_username,
                        &short_name,
                        None,
                        MiniAppLaunchMode::DirectLink,
                        None,
                        cx,
                    );
                }
            }
            FloatingGameTarget::LegacyCreation { creation_id } => {
                let already_running = self
                    .content_hub
                    .read(cx)
                    .active_game
                    .as_ref()
                    .is_some_and(|g| g.creation_id == creation_id);
                if already_running {
                    self.start_game_tick_loop_if_needed(cx);
                    return;
                }
                let found_creation = {
                    let h = self.content_hub.read(cx);
                    h.find_my_creation(&creation_id).cloned().or_else(|| {
                        h.find_catalog_item(&creation_id)
                            .map(catalog_item_to_temp_creation)
                    })
                };
                if let Some(creation) = found_creation {
                    self.launch_game_session_in_hub(creation, cx);
                } else {
                    self.overlays.floating_dock.game_status_notice =
                        Some(tr_str(&lang, "正在加载游戏数据…", "Loading game data…").to_string());
                    self.fetch_creation_detail_fenced(creation_id, cx);
                }
            }
        }
    }

    /// Dispatches a legacy `ActiveGameSession` input inside the Global Floating Dock Full View.
    fn floating_dock_dispatch_legacy_game_input(
        &mut self,
        input: GameInput,
        cx: &mut Context<Self>,
    ) {
        let mut emit_state: Option<(String, UpsertCreationStateRequest)> = None;
        let mut emit_score: Option<(
            String,
            gpui_telegram_proto::creations::SubmitGameScoreRequest,
        )> = None;
        let mut needs_ticks = false;
        self.content_hub.update(cx, |h, hcx| {
            if let Some(ref mut session) = h.active_game {
                let prev = session.snapshot().status;
                let next = session.apply_input(input);
                needs_ticks = session.needs_realtime_ticks();
                if matches!(next.status, GameStatus::Won | GameStatus::GameOver)
                    && prev != next.status
                {
                    emit_state = Some((
                        session.creation_id.clone(),
                        session.to_upsert_state_request(),
                    ));
                    if session.is_published
                        && session.supports_leaderboard
                        && !session.score_submitted
                    {
                        if let Some(req) = session.to_submit_score_request() {
                            session.score_submitted = true;
                            emit_score = Some((session.creation_id.clone(), req));
                        }
                    }
                }
                hcx.notify();
            }
        });
        if let Some((cid, req)) = emit_state {
            self.upsert_creation_state_fenced(cid, req, cx);
        }
        if let Some((cid, req)) = emit_score {
            self.submit_game_score_fenced(cid, req, cx);
        }
        if needs_ticks {
            self.start_game_tick_loop_if_needed(cx);
        }
        cx.notify();
    }

    /// Renders the active Global 3-State Floating Dock layer with default layout metrics.
    pub fn render_global_floating_dock_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_global_floating_dock_overlay_in_host(
            compute_floating_dock_layout_metrics(0.0, false),
            cx,
        )
    }

    /// Renders the active 3-State Floating Dock layer (State 1 `EdgeButton`, State 2
    /// `ExpandedBar`, or State 3 `FullView`) scoped to its tab-page host container.
    pub fn render_global_floating_dock_overlay_in_host(
        &self,
        metrics: FloatingDockLayoutMetrics,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return None;
        }
        let kind = self.overlays.floating_dock.kind?;
        match self.overlays.floating_dock.mode {
            GlobalFloatingDockMode::Hidden => None,
            GlobalFloatingDockMode::EdgeButton => {
                Some(self.render_floating_edge_button(kind, metrics, cx))
            }
            GlobalFloatingDockMode::ExpandedBar => {
                Some(self.render_floating_expanded_bar(kind, metrics, cx))
            }
            GlobalFloatingDockMode::FullView => Some(match kind {
                GlobalFloatingMediaKind::Music => {
                    self.render_floating_music_full_view(metrics, cx)
                }
                GlobalFloatingMediaKind::Book => self.render_floating_book_full_view(cx),
                GlobalFloatingMediaKind::Game => self.render_floating_game_full_view(cx),
            }),
        }
    }

    /// State 1 — Circular Floating Button anchored inside the active tab page (bottom-right).
    fn render_floating_edge_button(
        &self,
        kind: GlobalFloatingMediaKind,
        metrics: FloatingDockLayoutMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.theme_state.palette;
        let is_dark = pal.mode.is_dark();
        let is_active = self.overlays.floating_dock.is_playing_or_active;
        let (icon, accent) = match kind {
            GlobalFloatingMediaKind::Music => (IconName::HubMusic, MUSIC_GREEN),
            GlobalFloatingMediaKind::Book => (IconName::HubBooks, BOOK_AMBER),
            GlobalFloatingMediaKind::Game => (IconName::HubGames, GAME_INDIGO),
        };
        let bg = if is_dark {
            rgb(0x24262C)
        } else {
            rgb(0xFFFFFF)
        };
        let hover_bg = if is_dark {
            rgb(0x2E3139)
        } else {
            rgb(0xF6F7F9)
        };
        let border_col = if is_active {
            TdesktopThemePalette::rgba_with_alpha(accent, if is_dark { 0.42 } else { 0.30 })
        } else if is_dark {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.14)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.10)
        };
        let inner_tint =
            TdesktopThemePalette::rgba_with_alpha(accent, if is_dark { 0.22 } else { 0.14 });

        div()
            .id("global-floating-dock-edge-btn")
            .absolute()
            .right(px(16.0))
            .bottom(px(metrics.bottom_inset_px))
            .w(px(46.0))
            .h(px(46.0))
            .rounded_full()
            .bg(bg)
            .hover(move |s| s.bg(hover_bg))
            .border_1()
            .border_color(border_col)
            .shadow(pal.popover_shadows())
            .occlude()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.floating_dock_expand_bar(cx);
                }),
            )
            .child(
                div()
                    .w(px(34.0))
                    .h(px(34.0))
                    .rounded_full()
                    .bg(inner_tint)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon(icon, 18.0, accent)),
            )
            .when(is_active, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(5.0))
                        .right(px(5.0))
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded_full()
                        .bg(rgb(accent))
                        .border_1()
                        .border_color(bg),
                )
            })
            .into_any_element()
    }

    /// State 2 — Long Horizontal Floating Mini-Player Bar inside the active tab page.
    fn render_floating_expanded_bar(
        &self,
        kind: GlobalFloatingMediaKind,
        metrics: FloatingDockLayoutMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let is_dark = pal.mode.is_dark();

        let (icon, accent, default_title) = match kind {
            GlobalFloatingMediaKind::Music => (
                IconName::HubMusic,
                MUSIC_GREEN,
                tr_str(lang, "正在播放", "Now Playing"),
            ),
            GlobalFloatingMediaKind::Book => (
                IconName::HubBooks,
                BOOK_AMBER,
                tr_str(lang, "正在阅读", "Reading"),
            ),
            GlobalFloatingMediaKind::Game => (
                IconName::HubGames,
                GAME_INDIGO,
                tr_str(lang, "游戏中", "Playing Game"),
            ),
        };

        let title = if self.overlays.floating_dock.title.trim().is_empty() {
            default_title.to_string()
        } else {
            self.overlays.floating_dock.title.clone()
        };

        let (music_is_playing, music_progress_ratio, music_queue_len, music_cover, status_line) =
            match kind {
                GlobalFloatingMediaKind::Music => {
                    let h = self.content_hub.read(cx);
                    let snap = h.music_engine.snapshot();
                    let tr = h.music_engine.current_track();
                    let playing = snap.state == MusicPlaybackState::Playing;
                    let ratio = snap.progress_ratio.clamp(0.0, 1.0);
                    let q_len = snap.queue_len;
                    let cid = tr
                        .and_then(|t| t.creation_id.clone())
                        .or_else(|| h.music_now_playing_creation_id.clone())
                        .or_else(|| self.overlays.floating_dock.active_item_id.clone());
                    let cov = resolve_cover_artwork_for_creation(
                        h,
                        cid.as_deref(),
                        GlobalFloatingMediaKind::Music,
                    );
                    let artist = tr
                        .map(|t| t.artist.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let time_str = format!(
                        "{} / {}",
                        format_duration_ms(snap.position_ms),
                        format_duration_ms(snap.duration_ms)
                    );
                    let line = if let Some(artist_str) = artist {
                        format!("{artist_str} · {time_str}")
                    } else if playing {
                        format!("{} · {time_str}", tr_str(lang, "播放中", "Playing"))
                    } else {
                        format!("{} · {time_str}", tr_str(lang, "已暂停", "Paused"))
                    };
                    (playing, ratio, q_len, Some(cov), line)
                }
                GlobalFloatingMediaKind::Book => {
                    let h = self.content_hub.read(cx);
                    let line = if let Some(ref r) = h.book_reader {
                        format!(
                            "{} {}% · {} {}/{}",
                            tr_str(lang, "已读", "Read"),
                            r.progress_percent().round() as u8,
                            tr_str(lang, "第", "Ch"),
                            r.current_chapter_index + 1,
                            r.payload.chapters.len().max(1)
                        )
                    } else {
                        self.overlays.floating_dock.subtitle.clone()
                    };
                    (false, 0.0, 0, None, line)
                }
                GlobalFloatingMediaKind::Game => {
                    let line = if !self.overlays.floating_dock.subtitle.trim().is_empty() {
                        self.overlays.floating_dock.subtitle.clone()
                    } else {
                        tr_str(lang, "点击展开游戏画面", "Tap to open game").to_string()
                    };
                    (false, 0.0, 0, None, line)
                }
            };

        let surface_bg = if is_dark {
            rgb(0x24262C)
        } else {
            rgb(0xFFFFFF)
        };
        let border_col = if is_dark {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.14)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.10)
        };
        let btn_hover = if is_dark {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.10)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.06)
        };
        let progress_track_bg = if is_dark {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.07)
        };
        let fg_primary = rgb(pal.text_primary);
        let fg_muted = rgb(pal.text_secondary);

        let artwork_el: AnyElement = if let Some(ref cov) = music_cover {
            div()
                .w(px(36.0))
                .h(px(36.0))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .child(cover_artwork_box(cov, 36.0, 36.0, 18.0, MUSIC_GREEN))
                .into_any_element()
        } else {
            div()
                .w(px(36.0))
                .h(px(36.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.14))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(icon, 16.0, accent))
                .into_any_element()
        };

        let mut bar = div()
            .id("global-floating-dock-expanded-bar")
            .absolute()
            .bottom(px(metrics.bottom_inset_px))
            .h(px(56.0))
            .rounded(px(28.0))
            .bg(surface_bg)
            .border_1()
            .border_color(border_col)
            .shadow(pal.popover_shadows())
            .occlude()
            .overflow_hidden()
            .flex()
            .flex_col();

        if metrics.host_width_px > metrics.bar_max_width_px + 24.0 {
            let left_px = ((metrics.host_width_px - metrics.bar_max_width_px) * 0.5).max(12.0);
            bar = bar.left(px(left_px)).w(px(metrics.bar_max_width_px));
        } else if metrics.host_width_px > 0.0 {
            bar = bar.left(px(12.0)).right(px(12.0));
        } else {
            bar = bar.right(px(14.0)).w(px(metrics.bar_max_width_px));
        }

        bar.on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                // Left: clickable artwork + title/status body -> opens State 3 FullView
                .child(
                    div()
                        .id("global-floating-bar-body-open-full")
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.floating_dock_open_full_view(cx);
                            }),
                        )
                        .child(artwork_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg_primary)
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(fg_muted)
                                        .truncate()
                                        .child(status_line),
                                ),
                        ),
                )
                // Right controls: Primary transport + optional Next + Collapse-to-FAB + Close
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(match kind {
                            GlobalFloatingMediaKind::Music => div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("global-floating-bar-music-toggle")
                                        .cursor_pointer()
                                        .w(px(32.0))
                                        .h(px(32.0))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.16))
                                        .hover(move |s| {
                                            s.bg(TdesktopThemePalette::rgba_with_alpha(
                                                accent, 0.26,
                                            ))
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                let next_playing =
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        let _ = h.music_engine.toggle_play_pause();
                                                        hcx.notify();
                                                        h.music_engine.state()
                                                            == MusicPlaybackState::Playing
                                                    });
                                                this.overlays.floating_dock.is_playing_or_active =
                                                    next_playing;
                                                this.sync_music_playback_loop(cx);
                                                this.sync_moments_active_media_status(cx);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon(
                                            if music_is_playing {
                                                IconName::Pause
                                            } else {
                                                IconName::Play
                                            },
                                            13.0,
                                            accent,
                                        )),
                                )
                                .when(music_queue_len > 1, |row| {
                                    row.child(
                                        div()
                                            .id("global-floating-bar-music-next")
                                            .cursor_pointer()
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .rounded_full()
                                            .hover(move |s| s.bg(btn_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(12.5))
                                            .text_color(fg_primary)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        h.music_engine.next();
                                                        h.music_now_playing_creation_id = h
                                                            .music_engine
                                                            .current_track()
                                                            .and_then(|t| t.creation_id.clone());
                                                        hcx.notify();
                                                    });
                                                    this.refresh_floating_music_metadata_from_hub(
                                                        cx,
                                                    );
                                                    this.sync_music_playback_loop(cx);
                                                    cx.notify();
                                                }),
                                            )
                                            .child("⏭"),
                                    )
                                })
                                .into_any_element(),
                            GlobalFloatingMediaKind::Book => div()
                                .id("global-floating-bar-book-open")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.16))
                                .hover(move |s| {
                                    s.bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.26))
                                })
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_open_full_view(cx);
                                    }),
                                )
                                .child(tr_str(lang, "继续阅读", "Read"))
                                .into_any_element(),
                            GlobalFloatingMediaKind::Game => div()
                                .id("global-floating-bar-game-open")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.16))
                                .hover(move |s| {
                                    s.bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.26))
                                })
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_open_full_view(cx);
                                    }),
                                )
                                .child(tr_str(lang, "进入", "Play"))
                                .into_any_element(),
                        })
                        .child(
                            div()
                                .id("global-floating-bar-collapse-btn")
                                .cursor_pointer()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded_full()
                                .hover(move |s| s.bg(btn_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(14.0))
                                .text_color(fg_muted)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_collapse_to_edge(cx);
                                    }),
                                )
                                .child("›"),
                        )
                        .child(
                            div()
                                .id("global-floating-bar-close-btn")
                                .cursor_pointer()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded_full()
                                .hover(move |s| s.bg(btn_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .text_color(fg_muted)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_close_session(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                ),
        )
        .when(kind == GlobalFloatingMediaKind::Music, |el| {
            el.child(
                div()
                    .w_full()
                    .h(px(2.5))
                    .flex_shrink_0()
                    .bg(progress_track_bg)
                    .child(
                        div()
                            .h_full()
                            .w(relative(music_progress_ratio))
                            .bg(rgb(MUSIC_GREEN)),
                    ),
            )
        })
        .into_any_element()
    }

    /// State 3A — Standard Full Music Player Interface scoped inside the active tab page.
    fn render_floating_music_full_view(
        &self,
        metrics: FloatingDockLayoutMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.active_lang_id().to_string();
        let show_lyrics = self.overlays.floating_dock.music_lyrics_open;
        let show_queue = self.overlays.floating_dock.music_queue_open;
        let compact = metrics.compact_full_view;
        let hdr_px = if compact { 12.0 } else { 20.0 };
        let body_px = if compact { 16.0 } else { 28.0 };
        let cover_sz = if compact { 184.0 } else { 240.0 };
        let title_sz = if compact { 18.0 } else { 21.0 };
        let transport_gap = if compact { 20.0 } else { 28.0 };
        let play_btn_sz = if compact { 52.0 } else { 58.0 };

        let (snap, current_track, queue, active_lyric_idx, now_cid, cover, is_loved, play_count) = {
            let h = self.content_hub.read(cx);
            let snap = h.music_engine.snapshot();
            let tr = h.music_engine.current_track().cloned();
            let q = h.music_engine.queue().to_vec();
            let lyric_idx = h.music_engine.active_lyric_index();
            let cid = tr
                .as_ref()
                .and_then(|t| t.creation_id.clone())
                .or_else(|| h.music_now_playing_creation_id.clone())
                .or_else(|| self.overlays.floating_dock.active_item_id.clone());
            let cov = resolve_cover_artwork_for_creation(
                h,
                cid.as_deref(),
                GlobalFloatingMediaKind::Music,
            );
            let st_opt = cid.as_deref().and_then(|c| h.my_creation_states.get(c));
            let loved = st_opt.is_some_and(|s| s.favorite);
            let local_plays = st_opt
                .and_then(|s| serde_json::from_value::<MusicUserState>(s.state_json.clone()).ok())
                .map(|m| m.play_count as u64)
                .unwrap_or(0);
            let catalog_plays = cid
                .as_deref()
                .and_then(|c| h.find_catalog_item(c))
                .map(|item| item.engagement_count.max(0) as u64)
                .unwrap_or(0);
            (
                snap,
                tr,
                q,
                lyric_idx,
                cid,
                cov,
                loved,
                local_plays.max(catalog_plays),
            )
        };

        let is_playing = snap.state == MusicPlaybackState::Playing;
        let dur_ms = snap.duration_ms.max(1);
        let progress_ratio = snap.progress_ratio.clamp(0.0, 1.0);
        let filled_segments = ((progress_ratio * PROGRESS_SCRUB_SEGMENTS as f32).round() as usize)
            .min(PROGRESS_SCRUB_SEGMENTS);
        let is_muted = snap.volume <= 0.01;

        let track_title = current_track
            .as_ref()
            .map(|t| t.title.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.overlays.floating_dock.title.clone());
        let artist_name = current_track
            .as_ref()
            .map(|t| t.artist.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tr_str(&lang, "未知音乐人", "Unknown Artist").to_string());
        let album_name = current_track
            .as_ref()
            .map(|t| t.album.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| artist_name.clone());
        let track_lyrics = current_track
            .as_ref()
            .map(|t| t.lyrics.clone())
            .unwrap_or_default();

        let cover_tint = parse_hex_color(&cover.gradient_start_hex, 0x1E293B);
        let repeat_label = match snap.repeat_mode {
            MusicRepeatMode::Off => tr_str(&lang, "顺序", "Seq"),
            MusicRepeatMode::All => tr_str(&lang, "列表循环", "Loop All"),
            MusicRepeatMode::One => tr_str(&lang, "单曲循环", "Loop 1"),
        };

        let hover_glass = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12);
        let active_glass = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.18);
        let subtle_glass = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.07);
        let text_white = rgb(0xF8FAFC);
        let text_muted = TdesktopThemePalette::rgba_with_alpha(0xF8FAFC, 0.62);

        div()
            .id("global-floating-music-full-view")
            .absolute()
            .inset_0()
            .occlude()
            .bg(linear_gradient(
                160.0,
                linear_color_stop(rgb(blend_dark_atmosphere(cover_tint, 0.24)), 0.0),
                linear_color_stop(rgb(0x111318), 1.0),
            ))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            )
            // Top bar: `<` Minimize-to-FAB + Mini-bar | centered "音乐 · <Artist/Album>" | Queue + Close
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(54.0))
                    .px(px(hdr_px))
                    .border_b_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(if compact { 8.0 } else { 12.0 }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("floating-music-minimize-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 10.0 } else { 12.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_collapse_to_edge(cx);
                                        }),
                                    )
                                    .child(tg_icon(IconName::BackArrow, 13.5, 0xF8FAFC))
                                    .child(tr_str(&lang, "收起", "Minimize")),
                            )
                            .child(
                                div()
                                    .id("floating-music-to-bar-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 8.0 } else { 10.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(text_muted)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_collapse_to_bar(cx);
                                        }),
                                    )
                                    .child(if compact {
                                        "—"
                                    } else {
                                        tr_str(&lang, "横条", "Bar")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_muted)
                                    .truncate()
                                    .child(format!(
                                        "{} · {}",
                                        tr_str(&lang, "音乐", "Music"),
                                        album_name
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(if compact { 6.0 } else { 8.0 }))
                            .child(
                                div()
                                    .id("floating-music-top-queue-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 8.0 } else { 10.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(if show_queue { active_glass } else { subtle_glass })
                                    .hover(move |s| s.bg(hover_glass))
                                    .text_size(px(12.0))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            let next = !this.overlays.floating_dock.music_queue_open;
                                            this.overlays.floating_dock.music_queue_open = next;
                                            if next {
                                                this.overlays.floating_dock.music_lyrics_open = false;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(if compact {
                                        "≡".to_string()
                                    } else {
                                        format!("≡ {}", tr_str(&lang, "列表", "Queue"))
                                    }),
                            )
                            .child(
                                div()
                                    .id("floating-music-close-btn")
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(14.0))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_close_session(cx);
                                        }),
                                    )
                                    .child("×"),
                            ),
                    ),
            )
            // Center Showcase: Cover Art OR Synced Lyrics OR Queue List
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .px(px(body_px))
                    .py(px(if compact { 12.0 } else { 20.0 }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(if compact { 14.0 } else { 18.0 }))
                    .overflow_hidden()
                    .when(!show_lyrics && !show_queue, |center| {
                        center
                            .child(
                                div()
                                    .rounded(px(18.0))
                                    .shadow_lg()
                                    .child(cover_artwork_box(
                                        &cover,
                                        cover_sz,
                                        cover_sz,
                                        18.0,
                                        MUSIC_GREEN,
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(420.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .text_size(px(title_sz))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(text_white)
                                            .truncate()
                                            .child(track_title.clone()),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .text_size(px(13.0))
                                            .text_color(text_muted)
                                            .truncate()
                                            .child(artist_name.clone()),
                                    ),
                            )
                            // Action row: Love / Play count / Shuffle / Repeat
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(420.0))
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(if compact { 8.0 } else { 12.0 }))
                                    .when_some(now_cid.clone(), |row, cid_love| {
                                        row.child(
                                            div()
                                                .id("floating-music-love-btn")
                                                .cursor_pointer()
                                                .px(px(12.0))
                                                .py(px(5.0))
                                                .rounded(px(999.0))
                                                .bg(subtle_glass)
                                                .hover(move |s| s.bg(hover_glass))
                                                .text_size(px(12.5))
                                                .text_color(if is_loved {
                                                    rgb(0xFF4D6D)
                                                } else {
                                                    text_white
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.upsert_creation_state_fenced(
                                                            cid_love.clone(),
                                                            UpsertCreationStateRequest {
                                                                favorite: Some(!is_loved),
                                                                in_library: Some(true),
                                                                ..Default::default()
                                                            },
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(if is_loved {
                                                    format!("♥ {}", tr_str(&lang, "已喜欢", "Loved"))
                                                } else {
                                                    format!("♡ {}", tr_str(&lang, "喜欢", "Love"))
                                                }),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(999.0))
                                            .bg(subtle_glass)
                                            .text_size(px(12.0))
                                            .text_color(text_muted)
                                            .child(format!(
                                                "▷ {}{}",
                                                play_count,
                                                tr_str(&lang, "次", " plays")
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("floating-music-shuffle-btn")
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(999.0))
                                            .bg(if snap.shuffle {
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    MUSIC_GREEN,
                                                    0.26,
                                                )
                                            } else {
                                                subtle_glass
                                            })
                                            .hover(move |s| s.bg(hover_glass))
                                            .text_size(px(12.0))
                                            .text_color(if snap.shuffle {
                                                rgb(MUSIC_GREEN)
                                            } else {
                                                text_muted
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        let next = !h.music_engine.is_shuffle();
                                                        h.music_engine.set_shuffle(next);
                                                        hcx.notify();
                                                    });
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(&lang, "随机", "Shuffle")),
                                    )
                                    .child(
                                        div()
                                            .id("floating-music-repeat-btn")
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(999.0))
                                            .bg(if snap.repeat_mode != MusicRepeatMode::Off {
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    MUSIC_GREEN,
                                                    0.26,
                                                )
                                            } else {
                                                subtle_glass
                                            })
                                            .hover(move |s| s.bg(hover_glass))
                                            .text_size(px(12.0))
                                            .text_color(
                                                if snap.repeat_mode != MusicRepeatMode::Off {
                                                    rgb(MUSIC_GREEN)
                                                } else {
                                                    text_muted
                                                },
                                            )
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        let next =
                                                            h.music_engine.repeat_mode().cycle();
                                                        h.music_engine.set_repeat_mode(next);
                                                        hcx.notify();
                                                    });
                                                    cx.notify();
                                                }),
                                            )
                                            .child(repeat_label),
                                    ),
                            )
                    })
                    .when(show_lyrics, |center| {
                        center.child(
                            div()
                                .w_full()
                                .max_w(px(540.0))
                                .flex_1()
                                .min_h(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(cover_artwork_box(&cover, 44.0, 44.0, 8.0, MUSIC_GREEN))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .text_size(px(15.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(text_white)
                                                        .truncate()
                                                        .child(track_title.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(text_muted)
                                                        .truncate()
                                                        .child(artist_name.clone()),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("floating-music-lyrics-scroll")
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .overflow_y_scroll()
                                        .grid()
                                        .grid_cols(1)
                                        .gap(px(6.0))
                                        .when(track_lyrics.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .py(px(36.0))
                                                    .text_size(px(14.0))
                                                    .text_color(text_muted)
                                                    .child(tr_str(
                                                        &lang,
                                                        "当前曲目为纯音乐或暂无同步歌词",
                                                        "Instrumental track or no synced lyrics available",
                                                    )),
                                            )
                                        })
                                        .when(!track_lyrics.is_empty(), |el| {
                                            el.children(track_lyrics.iter().enumerate().map(
                                                |(idx, line)| {
                                                    let is_cur = active_lyric_idx == Some(idx);
                                                    let ts_ms = u64::from(line.timestamp_ms);
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "floating-lyric-line-{idx}"
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(12.0))
                                                        .py(px(8.0))
                                                        .rounded(px(10.0))
                                                        .bg(if is_cur {
                                                            active_glass
                                                        } else {
                                                            rgba(0x00000000)
                                                        })
                                                        .hover(move |s| s.bg(hover_glass))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(12.0))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.content_hub.update(cx, |h, hcx| {
                                                                    let _ = h.music_engine.seek_ms(ts_ms);
                                                                    hcx.notify();
                                                                });
                                                                this.sync_music_playback_loop(cx);
                                                                cx.notify();
                                                            }),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(40.0))
                                                                .text_size(px(11.0))
                                                                .text_color(text_muted)
                                                                .child(format_duration_ms(ts_ms)),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .text_size(px(if is_cur {
                                                                    16.0
                                                                } else {
                                                                    14.0
                                                                }))
                                                                .font_weight(if is_cur {
                                                                    FontWeight::BOLD
                                                                } else {
                                                                    FontWeight::NORMAL
                                                                })
                                                                .text_color(if is_cur {
                                                                    text_white
                                                                } else {
                                                                    text_muted
                                                                })
                                                                .child(line.text.clone()),
                                                        )
                                                },
                                            ))
                                        }),
                                ),
                        )
                    })
                    .when(!show_lyrics && show_queue, |center| {
                        center.child(
                            div()
                                .w_full()
                                .max_w(px(540.0))
                                .flex_1()
                                .min_h(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(text_white)
                                        .child(format!(
                                            "{} ({})",
                                            tr_str(&lang, "播放列表", "Playlist"),
                                            queue.len()
                                        )),
                                )
                                .child(
                                    div()
                                        .id("floating-music-queue-scroll")
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .overflow_y_scroll()
                                        .grid()
                                        .grid_cols(1)
                                        .gap(px(4.0))
                                        .children(queue.iter().enumerate().map(|(idx, tr)| {
                                            let is_cur = snap.current_index == Some(idx);
                                            div()
                                                .id(SharedString::from(format!(
                                                    "floating-queue-row-{idx}"
                                                )))
                                                .cursor_pointer()
                                                .px(px(12.0))
                                                .py(px(9.0))
                                                .rounded(px(10.0))
                                                .bg(if is_cur {
                                                    active_glass
                                                } else {
                                                    subtle_glass
                                                })
                                                .hover(move |s| s.bg(hover_glass))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(10.0))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.content_hub.update(cx, |h, hcx| {
                                                            let _ = h.music_engine.play_index(idx);
                                                            h.music_now_playing_creation_id = h
                                                                .music_engine
                                                                .current_track()
                                                                .and_then(|t| t.creation_id.clone());
                                                            hcx.notify();
                                                        });
                                                        this.refresh_floating_music_metadata_from_hub(
                                                            cx,
                                                        );
                                                        this.sync_music_playback_loop(cx);
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .text_size(px(13.0))
                                                        .font_weight(if is_cur {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(if is_cur {
                                                            rgb(MUSIC_GREEN)
                                                        } else {
                                                            text_white
                                                        })
                                                        .truncate()
                                                        .child(format!(
                                                            "{}. {} — {}",
                                                            idx + 1,
                                                            tr.title,
                                                            tr.artist
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(11.5))
                                                        .text_color(text_muted)
                                                        .child(format_duration_ms(tr.duration_ms)),
                                                )
                                        })),
                                ),
                        )
                    }),
            )
            // Bottom Progress Scrubber + Transport Controls + Utility Row
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .px(px(body_px))
                    .pb(px(if compact { 18.0 } else { 26.0 }))
                    .pt(px(8.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(if compact { 12.0 } else { 16.0 }))
                    // Interactive segmented progress bar + MM:SS timestamps
                    .child(
                        div()
                            .w_full()
                            .max_w(px(440.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("floating-music-progress-track")
                                    .w_full()
                                    .h(px(14.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(1.5))
                                    .children((0..PROGRESS_SCRUB_SEGMENTS).map(|seg| {
                                        let filled = seg < filled_segments;
                                        let target_ms = ((dur_ms as u128
                                            * (seg as u128 + 1))
                                            / PROGRESS_SCRUB_SEGMENTS as u128)
                                            as u64;
                                        div()
                                            .id(SharedString::from(format!(
                                                "floating-music-scrub-{seg}"
                                            )))
                                            .flex_1()
                                            .h(px(if filled { 4.5 } else { 3.5 }))
                                            .rounded(px(999.0))
                                            .cursor_pointer()
                                            .bg(if filled {
                                                rgb(0xFFFFFF)
                                            } else {
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    0xFFFFFF, 0.22,
                                                )
                                            })
                                            .hover(|s| s.bg(rgb(MUSIC_GREEN)))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        let _ = h.music_engine.seek_ms(target_ms);
                                                        hcx.notify();
                                                    });
                                                    this.sync_music_playback_loop(cx);
                                                    cx.notify();
                                                }),
                                            )
                                    })),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(11.0))
                                    .text_color(text_muted)
                                    .child(format_duration_ms(snap.position_ms))
                                    .child(format_duration_ms(snap.duration_ms)),
                            ),
                    )
                    // Transport Controls: Prev | Big Play/Pause | Next
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(transport_gap))
                            .child(
                                div()
                                    .id("floating-music-prev-btn")
                                    .cursor_pointer()
                                    .w(px(42.0))
                                    .h(px(42.0))
                                    .rounded_full()
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(17.0))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                h.music_engine.prev();
                                                h.music_now_playing_creation_id = h
                                                    .music_engine
                                                    .current_track()
                                                    .and_then(|t| t.creation_id.clone());
                                                hcx.notify();
                                            });
                                            this.refresh_floating_music_metadata_from_hub(cx);
                                            this.sync_music_playback_loop(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child("⏮"),
                            )
                            .child(
                                div()
                                    .id("floating-music-play-pause-btn")
                                    .cursor_pointer()
                                    .w(px(play_btn_sz))
                                    .h(px(play_btn_sz))
                                    .rounded_full()
                                    .bg(rgb(0xFFFFFF))
                                    .hover(|s| s.bg(rgb(0xE2E8F0)))
                                    .shadow_md()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            let next_playing =
                                                this.content_hub.update(cx, |h, hcx| {
                                                    let _ = h.music_engine.toggle_play_pause();
                                                    hcx.notify();
                                                    h.music_engine.state()
                                                        == MusicPlaybackState::Playing
                                                });
                                            this.overlays.floating_dock.is_playing_or_active =
                                                next_playing;
                                            this.sync_music_playback_loop(cx);
                                            this.sync_moments_active_media_status(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(
                                        if is_playing {
                                            IconName::Pause
                                        } else {
                                            IconName::Play
                                        },
                                        if compact { 22.0 } else { 24.0 },
                                        0x111318,
                                    )),
                            )
                            .child(
                                div()
                                    .id("floating-music-next-btn")
                                    .cursor_pointer()
                                    .w(px(42.0))
                                    .h(px(42.0))
                                    .rounded_full()
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(17.0))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                h.music_engine.next();
                                                h.music_now_playing_creation_id = h
                                                    .music_engine
                                                    .current_track()
                                                    .and_then(|t| t.creation_id.clone());
                                                hcx.notify();
                                            });
                                            this.refresh_floating_music_metadata_from_hub(cx);
                                            this.sync_music_playback_loop(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child("⏭"),
                            ),
                    )
                    // Bottom utility row: Lyrics (`词`), Mute, Queue (`≡`)
                    .child(
                        div()
                            .w_full()
                            .max_w(px(440.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(if compact { 6.0 } else { 12.0 }))
                            .pt(px(4.0))
                            .child(
                                div()
                                    .id("floating-music-lyrics-toggle-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 10.0 } else { 12.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(if show_lyrics {
                                        TdesktopThemePalette::rgba_with_alpha(MUSIC_GREEN, 0.25)
                                    } else {
                                        subtle_glass
                                    })
                                    .hover(move |s| s.bg(hover_glass))
                                    .text_size(px(if compact { 12.0 } else { 12.5 }))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if show_lyrics {
                                        rgb(MUSIC_GREEN)
                                    } else {
                                        text_white
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            let next =
                                                !this.overlays.floating_dock.music_lyrics_open;
                                            this.overlays.floating_dock.music_lyrics_open = next;
                                            if next {
                                                this.overlays.floating_dock.music_queue_open =
                                                    false;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(&lang, "词 · 歌词", "Lyrics")),
                            )
                            .child(
                                div()
                                    .id("floating-music-mute-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 10.0 } else { 12.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .text_size(px(if compact { 12.0 } else { 12.5 }))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                let next = if is_muted { 1.0 } else { 0.0 };
                                                h.music_engine.set_volume(next);
                                                hcx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_muted {
                                        tr_str(&lang, "静音", "Muted")
                                    } else {
                                        tr_str(&lang, "音量 100%", "Sound On")
                                    }),
                            )
                            .child(
                                div()
                                    .id("floating-music-bottom-queue-btn")
                                    .cursor_pointer()
                                    .px(px(if compact { 10.0 } else { 12.0 }))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(if show_queue {
                                        TdesktopThemePalette::rgba_with_alpha(MUSIC_GREEN, 0.25)
                                    } else {
                                        subtle_glass
                                    })
                                    .hover(move |s| s.bg(hover_glass))
                                    .text_size(px(if compact { 12.0 } else { 12.5 }))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if show_queue {
                                        rgb(MUSIC_GREEN)
                                    } else {
                                        text_white
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            let next =
                                                !this.overlays.floating_dock.music_queue_open;
                                            this.overlays.floating_dock.music_queue_open = next;
                                            if next {
                                                this.overlays.floating_dock.music_lyrics_open =
                                                    false;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(&lang, "≡ 队列", "≡ Queue")),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// State 3B — Full Book Reader Overlay wrapping `BookReaderState`.
    fn render_floating_book_full_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.active_lang_id().to_string();
        let reader_opt = self.content_hub.read(cx).book_reader.clone();
        let Some(reader) = reader_opt else {
            return self.render_floating_empty_fallback(
                GlobalFloatingMediaKind::Book,
                tr_str(&lang, "正在加载图书内容…", "Loading book content…"),
                cx,
            );
        };

        let (paper_bg, chrome_bg, text_fg, secondary_fg, accent_fg, border_rgb) =
            reader.theme.colors();
        let chapter_opt = reader.payload.chapters.get(reader.current_chapter_index);
        let chapter_title = chapter_opt
            .map(|c| c.title.clone())
            .unwrap_or_else(|| reader.title.clone());
        let chapter_subtitle = chapter_opt.and_then(|c| c.subtitle.clone());
        let page_blocks: Vec<BookRichBlock> = chapter_opt
            .and_then(|c| c.pages.get(reader.current_page_index))
            .map(|p| p.blocks.clone())
            .unwrap_or_default();

        let progress_pct = reader.progress_percent();
        let is_bookmarked = reader.is_current_page_bookmarked();
        let total_chapters = reader.payload.chapters.len().max(1);
        let current_ch_pages = chapter_opt.map(|c| c.pages.len().max(1)).unwrap_or(1);
        let can_prev = reader.current_chapter_index > 0 || reader.current_page_index > 0;
        let can_next = reader.current_page_index + 1 < current_ch_pages
            || reader.current_chapter_index + 1 < reader.payload.chapters.len();
        let btn_bg = TdesktopThemePalette::rgba_with_alpha(text_fg, 0.08);
        let btn_hover = TdesktopThemePalette::rgba_with_alpha(text_fg, 0.14);

        div()
            .id("global-floating-book-full-view")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgb(paper_bg))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            )
            // Top reader toolbar
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(52.0))
                    .px(px(18.0))
                    .bg(rgb(chrome_bg))
                    .border_b_1()
                    .border_color(rgb(border_rgb))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("floating-book-minimize-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(btn_bg)
                                    .hover(move |s| s.bg(btn_hover))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(text_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_collapse_to_edge(cx);
                                        }),
                                    )
                                    .child(tg_icon(IconName::BackArrow, 13.0, text_fg))
                                    .child(tr_str(&lang, "收起", "Minimize")),
                            )
                            .child(
                                div()
                                    .id("floating-book-toc-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(if reader.toc_open {
                                        TdesktopThemePalette::rgba_with_alpha(accent_fg, 0.20)
                                    } else {
                                        btn_bg
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if reader.toc_open {
                                        accent_fg
                                    } else {
                                        text_fg
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                if let Some(ref mut r) = h.book_reader {
                                                    r.toc_open = !r.toc_open;
                                                }
                                                hcx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(&lang, "目录", "Contents")),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(text_fg))
                                    .truncate()
                                    .child(reader.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(secondary_fg))
                                    .truncate()
                                    .child(format!("{} · {}", reader.author, chapter_title)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("floating-book-aa-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(if reader.appearance_open {
                                        TdesktopThemePalette::rgba_with_alpha(accent_fg, 0.20)
                                    } else {
                                        btn_bg
                                    })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if reader.appearance_open {
                                        accent_fg
                                    } else {
                                        text_fg
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                if let Some(ref mut r) = h.book_reader {
                                                    r.appearance_open = !r.appearance_open;
                                                }
                                                hcx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child("Aa"),
                            )
                            .child(
                                div()
                                    .id("floating-book-bookmark-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(if is_bookmarked {
                                        TdesktopThemePalette::rgba_with_alpha(BOOK_AMBER, 0.22)
                                    } else {
                                        btn_bg
                                    })
                                    .text_size(px(12.0))
                                    .text_color(rgb(if is_bookmarked {
                                        BOOK_AMBER
                                    } else {
                                        text_fg
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                if let Some(ref mut r) = h.book_reader {
                                                    r.toggle_current_bookmark(None);
                                                }
                                                hcx.notify();
                                            });
                                            this.persist_active_book_reader_progress(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_bookmarked { "★" } else { "☆" }),
                            )
                            .child(
                                div()
                                    .id("floating-book-close-btn")
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(btn_bg)
                                    .hover(move |s| s.bg(btn_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(14.0))
                                    .text_color(rgb(text_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_close_session(cx);
                                        }),
                                    )
                                    .child("×"),
                            ),
                    ),
            )
            // Optional Aa Appearance bar (Themes + Font Family + Font Size)
            .when(reader.appearance_open, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .px(px(20.0))
                        .py(px(10.0))
                        .bg(rgb(chrome_bg))
                        .border_b_1()
                        .border_color(rgb(border_rgb))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(div().flex().items_center().gap(px(6.0)).children(
                            BookReaderTheme::ALL.iter().map(|&t| {
                                let (t_bg, _, t_fg, _, _, _) = t.colors();
                                let active = reader.theme == t;
                                div()
                                    .id(SharedString::from(format!("floating-book-theme-{t:?}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(t_bg))
                                    .border_1()
                                    .border_color(if active {
                                        rgb(BOOK_AMBER)
                                    } else {
                                        rgb(border_rgb)
                                    })
                                    .text_size(px(11.5))
                                    .text_color(rgb(t_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                if let Some(ref mut r) = h.book_reader {
                                                    r.set_theme(t);
                                                }
                                                hcx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(t.label(&lang))
                            }),
                        ))
                        .child(div().flex().items_center().gap(px(6.0)).children(
                            BookReaderFontFamily::ALL.iter().map(|&fam| {
                                let active = reader.font_family == fam;
                                div()
                                    .id(SharedString::from(format!("floating-book-font-{fam:?}")))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(8.0))
                                    .bg(if active {
                                        TdesktopThemePalette::rgba_with_alpha(accent_fg, 0.22)
                                    } else {
                                        btn_bg
                                    })
                                    .text_size(px(11.5))
                                    .text_color(rgb(text_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.content_hub.update(cx, |h, hcx| {
                                                if let Some(ref mut r) = h.book_reader {
                                                    r.set_font_family(fam);
                                                }
                                                hcx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(fam.label(&lang))
                            }),
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("floating-book-font-dec")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(8.0))
                                        .bg(btn_bg)
                                        .text_size(px(12.0))
                                        .text_color(rgb(text_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.content_hub.update(cx, |h, hcx| {
                                                    if let Some(ref mut r) = h.book_reader {
                                                        r.decrease_font_size();
                                                    }
                                                    hcx.notify();
                                                });
                                                cx.notify();
                                            }),
                                        )
                                        .child("A-"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(secondary_fg))
                                        .child(format!("{}px", reader.font_size_px.round() as i32)),
                                )
                                .child(
                                    div()
                                        .id("floating-book-font-inc")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(8.0))
                                        .bg(btn_bg)
                                        .text_size(px(12.0))
                                        .text_color(rgb(text_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.content_hub.update(cx, |h, hcx| {
                                                    if let Some(ref mut r) = h.book_reader {
                                                        r.increase_font_size();
                                                    }
                                                    hcx.notify();
                                                });
                                                cx.notify();
                                            }),
                                        )
                                        .child("A+"),
                                ),
                        ),
                )
            })
            // Main body: optional TOC drawer + scrollable paper reading column
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .when(reader.toc_open, |body| {
                        body.child(
                            div()
                                .id("floating-book-toc-drawer")
                                .w(px(260.0))
                                .flex_shrink_0()
                                .h_full()
                                .bg(rgb(chrome_bg))
                                .border_r_1()
                                .border_color(rgb(border_rgb))
                                .p(px(12.0))
                                .overflow_y_scroll()
                                .grid()
                                .grid_cols(1)
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(secondary_fg))
                                        .pb(px(4.0))
                                        .child(tr_str(&lang, "章节目录", "Chapters")),
                                )
                                .children(reader.payload.chapters.iter().enumerate().map(
                                    |(idx, ch)| {
                                        let is_cur = idx == reader.current_chapter_index;
                                        div()
                                            .id(SharedString::from(format!(
                                                "floating-book-ch-{idx}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(if is_cur {
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    BOOK_AMBER, 0.18,
                                                )
                                            } else {
                                                rgba(0x00000000)
                                            })
                                            .hover(move |s| s.bg(btn_hover))
                                            .text_size(px(12.5))
                                            .font_weight(if is_cur {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if is_cur {
                                                BOOK_AMBER
                                            } else {
                                                text_fg
                                            }))
                                            .truncate()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.content_hub.update(cx, |h, hcx| {
                                                        if let Some(ref mut r) = h.book_reader {
                                                            r.jump_to_chapter(idx);
                                                        }
                                                        hcx.notify();
                                                    });
                                                    this.persist_active_book_reader_progress(cx);
                                                    this.sync_moments_vertical_snapshots(cx);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(format!("{}. {}", idx + 1, ch.title))
                                    },
                                )),
                        )
                    })
                    .child(
                        div()
                            .id("floating-book-paper-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .overflow_y_scroll()
                            .px(px(32.0))
                            .py(px(28.0))
                            .grid()
                            .grid_cols(1)
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(720.0))
                                    .mx_auto()
                                    .font_family(reader.font_family.font_name())
                                    .flex()
                                    .flex_col()
                                    .gap(px(14.0))
                                    .child(
                                        div()
                                            .text_size(px(reader.font_size_px * 1.45))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(text_fg))
                                            .child(chapter_title),
                                    )
                                    .when_some(chapter_subtitle, |col, sub| {
                                        col.child(
                                            div()
                                                .text_size(px(reader.font_size_px * 0.92))
                                                .text_color(rgb(secondary_fg))
                                                .child(sub),
                                        )
                                    })
                                    .when(page_blocks.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .text_size(px(reader.font_size_px))
                                                .line_height(px(reader.font_size_px * 1.7))
                                                .text_color(rgb(text_fg))
                                                .child(if !reader.summary.trim().is_empty() {
                                                    reader.summary.clone()
                                                } else {
                                                    tr_str(
                                                        &lang,
                                                        "本页暂无正文内容。",
                                                        "No content on this page.",
                                                    )
                                                    .to_string()
                                                }),
                                        )
                                    })
                                    .children(page_blocks.iter().map(|block| {
                                        render_floating_book_block(
                                            block,
                                            reader.font_size_px,
                                            text_fg,
                                            secondary_fg,
                                            accent_fg,
                                            border_rgb,
                                        )
                                    })),
                            ),
                    ),
            )
            // Bottom page turn & reading progress footer
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(52.0))
                    .px(px(20.0))
                    .bg(rgb(chrome_bg))
                    .border_t_1()
                    .border_color(rgb(border_rgb))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    .child(
                        div()
                            .id("floating-book-prev-page-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(btn_bg)
                            .opacity(if can_prev { 1.0 } else { 0.4 })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(text_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !can_prev {
                                        return;
                                    }
                                    this.content_hub.update(cx, |h, hcx| {
                                        if let Some(ref mut r) = h.book_reader {
                                            r.prev_page();
                                        }
                                        hcx.notify();
                                    });
                                    this.persist_active_book_reader_progress(cx);
                                    this.sync_moments_vertical_snapshots(cx);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(&lang, "← 上一页", "← Previous")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .max_w(px(340.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(text_fg, 0.14))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative((progress_pct / 100.0).clamp(0.0, 1.0)))
                                            .bg(rgb(BOOK_AMBER)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(secondary_fg))
                                    .child(format!(
                                        "{} {}/{} · {} {}/{} · {}%",
                                        tr_str(&lang, "第", "Ch"),
                                        reader.current_chapter_index + 1,
                                        total_chapters,
                                        tr_str(&lang, "页", "P"),
                                        reader.current_page_index + 1,
                                        current_ch_pages,
                                        progress_pct.round() as u8
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("floating-book-next-page-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(btn_bg)
                            .opacity(if can_next { 1.0 } else { 0.4 })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(text_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !can_next {
                                        return;
                                    }
                                    this.content_hub.update(cx, |h, hcx| {
                                        if let Some(ref mut r) = h.book_reader {
                                            r.next_page();
                                        }
                                        hcx.notify();
                                    });
                                    this.persist_active_book_reader_progress(cx);
                                    this.sync_moments_vertical_snapshots(cx);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(&lang, "下一页 →", "Next →")),
                    ),
            )
            .into_any_element()
    }

    /// State 3C — Full Game Overlay supporting BOTH MiniApp Games (`.fapp` / `hostedUrl`)
    /// and legacy `ActiveGameSession` games.
    fn render_floating_game_full_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.active_lang_id().to_string();
        let title = if self.overlays.floating_dock.title.trim().is_empty() {
            tr_str(&lang, "游戏", "Game").to_string()
        } else {
            self.overlays.floating_dock.title.clone()
        };
        let subtitle = self.overlays.floating_dock.subtitle.clone();
        let notice = self.overlays.floating_dock.game_status_notice.clone();
        let game_wv = self.overlays.floating_dock.game_webview.clone();
        let target = self.overlays.floating_dock.game_target.clone();
        let is_legacy = matches!(target, Some(FloatingGameTarget::LegacyCreation { .. }));
        let legacy_session = if is_legacy {
            self.content_hub.read(cx).active_game.clone()
        } else {
            None
        };

        let subtle_glass = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08);
        let hover_glass = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.16);
        let text_white = rgb(0xF8FAFC);
        let text_muted = TdesktopThemePalette::rgba_with_alpha(0xF8FAFC, 0.62);

        let fapp_id_for_dock = match &target {
            Some(FloatingGameTarget::InstalledFapp { app_id, .. })
            | Some(FloatingGameTarget::HostedUrl { app_id, .. }) => Some(app_id.clone()),
            _ => None,
        };

        div()
            .id("global-floating-game-full-view")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgb(0x0E1016))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            )
            // Top bar: `< 收起` | centered Game Title | Reload / Dock / Restart | `× 结束游戏`
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(52.0))
                    .px(px(18.0))
                    .bg(rgb(0x161923))
                    .border_b_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .id("floating-game-minimize-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(999.0))
                            .bg(subtle_glass)
                            .hover(move |s| s.bg(hover_glass))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_white)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.floating_dock_collapse_to_edge(cx);
                                }),
                            )
                            .child(tg_icon(IconName::BackArrow, 13.0, 0xF8FAFC))
                            .child(tr_str(&lang, "收起悬浮球", "Minimize")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(tg_icon(IconName::HubGames, 15.0, GAME_INDIGO))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(text_white)
                                            .truncate()
                                            .child(title),
                                    ),
                            )
                            .when(!subtitle.trim().is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(text_muted)
                                        .truncate()
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(game_wv.is_some(), |row| {
                                row.child(
                                    div()
                                        .id("floating-game-reload-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(8.0))
                                        .bg(subtle_glass)
                                        .hover(move |s| s.bg(hover_glass))
                                        .text_size(px(11.5))
                                        .text_color(text_white)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(ref wv) =
                                                    this.overlays.floating_dock.game_webview
                                                {
                                                    wv.update(cx, |w, wcx| {
                                                        w.reload_webview();
                                                        wcx.notify();
                                                    });
                                                }
                                            }),
                                        )
                                        .child(tr_str(&lang, "刷新", "Reload")),
                                )
                            })
                            .when_some(fapp_id_for_dock, |row, app_id_dock| {
                                row.child(
                                    div()
                                        .id("floating-game-dock-sidebar-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(8.0))
                                        .bg(subtle_glass)
                                        .hover(move |s| s.bg(hover_glass))
                                        .text_size(px(11.5))
                                        .text_color(text_white)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.floating_dock_collapse_to_edge(cx);
                                                let _ = this.launch_installed_fapp_offline(
                                                    &app_id_dock,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(&lang, "侧边栏打开", "Open in Sidebar")),
                                )
                            })
                            .when(legacy_session.is_some(), |row| {
                                row.child(
                                    div()
                                        .id("floating-game-legacy-restart-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(8.0))
                                        .bg(subtle_glass)
                                        .hover(move |s| s.bg(hover_glass))
                                        .text_size(px(11.5))
                                        .text_color(text_white)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.content_hub.update(cx, |h, hcx| {
                                                    if let Some(ref mut g) = h.active_game {
                                                        g.restart();
                                                    }
                                                    hcx.notify();
                                                });
                                                this.start_game_tick_loop_if_needed(cx);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "重开", "Restart")),
                                )
                            })
                            .child(
                                div()
                                    .id("floating-game-close-btn")
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(subtle_glass)
                                    .hover(move |s| s.bg(hover_glass))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(14.0))
                                    .text_color(text_white)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_dock_close_session(cx);
                                        }),
                                    )
                                    .child("×"),
                            ),
                    ),
            )
            // Body: Live MiniApp Game WebView OR Legacy Interactive Runtime OR Status Notice
            .child(if let Some(wv) = game_wv {
                div()
                    .id("floating-game-webview-host")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(wv)
                    .into_any_element()
            } else if let Some(session) = legacy_session {
                self.render_floating_legacy_game_body(session, &lang, cx)
            } else {
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.0))
                    .child(tg_icon(IconName::HubGames, 40.0, GAME_INDIGO))
                    .child(div().text_size(px(14.0)).text_color(text_white).child(
                        notice.unwrap_or_else(|| {
                            tr_str(&lang, "正在准备游戏运行环境…", "Preparing game runtime…")
                                .to_string()
                        }),
                    ))
                    .child(
                        div()
                            .id("floating-game-retry-btn")
                            .cursor_pointer()
                            .px(px(16.0))
                            .py(px(7.0))
                            .rounded(px(999.0))
                            .bg(rgb(GAME_INDIGO))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_white)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.ensure_floating_dock_game_runtime_ready(cx);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(&lang, "重试启动", "Retry Launch")),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_floating_legacy_game_body(
        &self,
        session: crate::views::content_hub::ActiveGameSession,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snap = session.snapshot();
        let text_white = rgb(0xF8FAFC);
        let text_muted = TdesktopThemePalette::rgba_with_alpha(0xF8FAFC, 0.65);
        let card_bg = rgb(0x181C26);
        let border_col = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12);
        let show_dpad = matches!(
            snap.state,
            GameRuntimeState::ArcadeDodge { .. }
                | GameRuntimeState::SnakeGrid { .. }
                | GameRuntimeState::GridPuzzle { .. }
        );

        let board = match snap.state.clone() {
            GameRuntimeState::GridPuzzle {
                level_index,
                total_levels,
                level_title,
                grid,
                moves_used,
                ..
            } => {
                div()
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(border_col)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_white)
                            .child(format!(
                                "{} {}/{} · {} ({}: {moves_used})",
                                tr_str(lang, "关卡", "Level"),
                                level_index + 1,
                                total_levels,
                                level_title,
                                tr_str(lang, "步数", "Moves")
                            )),
                    )
                    .child(div().flex().flex_col().gap(px(6.0)).children(
                        grid.iter().enumerate().map(|(r, row)| {
                            div()
                                .flex()
                                .gap(px(6.0))
                                .children(row.iter().enumerate().map(|(c, &val)| {
                                    div()
                                        .id(SharedString::from(format!("fg-gp-{r}-{c}")))
                                        .cursor_pointer()
                                        .w(px(54.0))
                                        .h(px(54.0))
                                        .rounded(px(10.0))
                                        .bg(if val == 0 {
                                            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.05)
                                        } else {
                                            TdesktopThemePalette::rgba_with_alpha(GAME_INDIGO, 0.35)
                                        })
                                        .border_1()
                                        .border_color(border_col)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(text_white)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.floating_dock_dispatch_legacy_game_input(
                                                    GameInput::ClickCell { row: r, col: c },
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(if val == 0 {
                                            String::new()
                                        } else {
                                            val.to_string()
                                        })
                                }))
                        }),
                    ))
                    .into_any_element()
            }
            GameRuntimeState::TriviaQuiz {
                current_question_index,
                total_questions,
                prompt,
                choices,
                selected_choice,
                awaiting_next,
                ..
            } => div()
                .w_full()
                .max_w(px(560.0))
                .p(px(20.0))
                .rounded(px(14.0))
                .bg(card_bg)
                .border_1()
                .border_color(border_col)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(format!(
                            "Q {}/{}",
                            current_question_index + 1,
                            total_questions.max(1)
                        )),
                )
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_white)
                        .child(prompt),
                )
                .children(choices.iter().enumerate().map(|(idx, label)| {
                    let chosen = selected_choice == Some(idx);
                    div()
                        .id(SharedString::from(format!("fg-trivia-{idx}")))
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(if chosen {
                            TdesktopThemePalette::rgba_with_alpha(GAME_INDIGO, 0.35)
                        } else {
                            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.06)
                        })
                        .border_1()
                        .border_color(border_col)
                        .text_size(px(13.5))
                        .text_color(text_white)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.floating_dock_dispatch_legacy_game_input(
                                    GameInput::SelectOption(idx),
                                    cx,
                                );
                            }),
                        )
                        .child(label.clone())
                }))
                .when(awaiting_next, |col| {
                    col.child(
                        div().w_full().flex().justify_end().child(
                            div()
                                .id("fg-trivia-next")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(999.0))
                                .bg(rgb(GAME_INDIGO))
                                .text_size(px(12.5))
                                .text_color(text_white)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_dispatch_legacy_game_input(
                                            GameInput::Confirm,
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "下一题 →", "Next →")),
                        ),
                    )
                })
                .into_any_element(),
            GameRuntimeState::InteractiveFiction {
                title,
                body,
                choices,
                ..
            } => div()
                .w_full()
                .max_w(px(580.0))
                .p(px(20.0))
                .rounded(px(14.0))
                .bg(card_bg)
                .border_1()
                .border_color(border_col)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text_white)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .line_height(px(22.0))
                        .text_color(text_muted)
                        .child(body),
                )
                .children(choices.iter().map(|ch| {
                    let idx = ch.index;
                    div()
                        .id(SharedString::from(format!("fg-if-{idx}")))
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(9.0))
                        .rounded(px(10.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(GAME_INDIGO, 0.24))
                        .text_size(px(13.0))
                        .text_color(text_white)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.floating_dock_dispatch_legacy_game_input(
                                    GameInput::SelectOption(idx),
                                    cx,
                                );
                            }),
                        )
                        .child(ch.label.clone())
                }))
                .into_any_element(),
            GameRuntimeState::CardMatch {
                cols,
                cards,
                matched_pairs,
                total_pairs,
                moves,
                ..
            } => div()
                .w_full()
                .max_w(px(((cols.max(2) as f32) * 86.0).min(560.0)))
                .p(px(16.0))
                .rounded(px(14.0))
                .bg(card_bg)
                .border_1()
                .border_color(border_col)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(text_muted)
                        .child(format!(
                            "{}: {matched_pairs}/{total_pairs} · {}: {moves}",
                            tr_str(lang, "已配对", "Matched"),
                            tr_str(lang, "步数", "Moves")
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px(8.0))
                        .children(cards.iter().map(|card| {
                            let r = card.row;
                            let c = card.col;
                            let revealed = card.face != CardFaceState::FaceDown;
                            div()
                                .id(SharedString::from(format!("fg-card-{}", card.index)))
                                .cursor_pointer()
                                .w(px(72.0))
                                .h(px(80.0))
                                .rounded(px(10.0))
                                .bg(if card.face == CardFaceState::Matched {
                                    TdesktopThemePalette::rgba_with_alpha(MUSIC_GREEN, 0.26)
                                } else if revealed {
                                    TdesktopThemePalette::rgba_with_alpha(GAME_INDIGO, 0.34)
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08)
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(22.0))
                                .text_color(text_white)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_dispatch_legacy_game_input(
                                            GameInput::ClickCell { row: r, col: c },
                                            cx,
                                        );
                                    }),
                                )
                                .child(if revealed {
                                    if card.symbol.trim().is_empty() {
                                        "★".to_string()
                                    } else {
                                        card.symbol.clone()
                                    }
                                } else {
                                    "✦".to_string()
                                })
                        })),
                )
                .into_any_element(),
            GameRuntimeState::MiniAppLaunch {
                bot_username,
                short_name,
                ..
            } => {
                let b = bot_username.clone();
                let s = short_name.clone();
                div()
                    .p(px(22.0))
                    .rounded(px(14.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(border_col)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(text_white)
                            .child(format!("@{bot_username}/{short_name}")),
                    )
                    .child(
                        div()
                            .id("fg-launch-miniapp-btn")
                            .cursor_pointer()
                            .px(px(16.0))
                            .py(px(8.0))
                            .rounded(px(999.0))
                            .bg(rgb(GAME_INDIGO))
                            .text_size(px(13.0))
                            .text_color(text_white)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.floating_dock_collapse_to_edge(cx);
                                    this.launch_miniapp(
                                        &b,
                                        &s,
                                        None,
                                        MiniAppLaunchMode::DirectLink,
                                        None,
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "启动小程序游戏", "Launch MiniApp Game")),
                    )
                    .into_any_element()
            }
            GameRuntimeState::ArcadeDodge {
                entities,
                ticks_simulated,
                ..
            } => div()
                .w_full()
                .max_w(px(460.0))
                .p(px(22.0))
                .rounded(px(14.0))
                .bg(card_bg)
                .border_1()
                .border_color(border_col)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_white)
                        .child(format!(
                            "Arcade Dodge · {} {} · Tick #{ticks_simulated}",
                            entities.len(),
                            tr_str(lang, "个目标", "entities")
                        )),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(tr_str(
                            lang,
                            "使用下方方向键控制移动躲避障碍",
                            "Use the directional controls below to dodge hazards",
                        )),
                )
                .into_any_element(),
            GameRuntimeState::SnakeGrid {
                grid_width,
                grid_height,
                segments,
                food,
                ..
            } => {
                let w = grid_width.clamp(6, 20);
                let h = grid_height.clamp(6, 16);
                div()
                    .p(px(14.0))
                    .rounded(px(14.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(border_col)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children((0..h).map(|y| {
                        div().flex().gap(px(2.0)).children((0..w).map(|x| {
                            let is_head = segments
                                .first()
                                .is_some_and(|s| s.x == x as i32 && s.y == y as i32);
                            let is_body = segments
                                .iter()
                                .skip(1)
                                .any(|s| s.x == x as i32 && s.y == y as i32);
                            let is_food = food.is_some_and(|f| f.x == x as i32 && f.y == y as i32);
                            let cell_bg = if is_head {
                                rgb(MUSIC_GREEN)
                            } else if is_body {
                                TdesktopThemePalette::rgba_with_alpha(MUSIC_GREEN, 0.55)
                            } else if is_food {
                                rgb(0xF59E0B)
                            } else {
                                TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.05)
                            };
                            div().w(px(16.0)).h(px(16.0)).rounded(px(3.0)).bg(cell_bg)
                        }))
                    }))
                    .into_any_element()
            }
        };

        div()
            .id("floating-legacy-game-scroll")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .grid()
            .grid_cols(1)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded(px(999.0))
                                    .bg(card_bg)
                                    .text_size(px(12.5))
                                    .text_color(text_white)
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "得分", "Score"),
                                        snap.score
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded(px(999.0))
                                    .bg(card_bg)
                                    .text_size(px(12.5))
                                    .text_color(text_muted)
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "最高分", "Best"),
                                        snap.high_score
                                    )),
                            ),
                    )
                    .child(board)
                    .when(show_dpad, |col| {
                        let dpad_btn = |id: &'static str, label: &'static str, input: GameInput| {
                            div()
                                .id(id)
                                .cursor_pointer()
                                .w(px(44.0))
                                .h(px(36.0))
                                .rounded(px(10.0))
                                .bg(card_bg)
                                .border_1()
                                .border_color(border_col)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(15.0))
                                .text_color(text_white)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.floating_dock_dispatch_legacy_game_input(input, cx);
                                    }),
                                )
                                .child(label)
                        };
                        col.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .child(dpad_btn("fg-dpad-up", "↑", GameInput::MoveUp))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(8.0))
                                        .child(dpad_btn("fg-dpad-left", "←", GameInput::MoveLeft))
                                        .child(dpad_btn("fg-dpad-down", "↓", GameInput::MoveDown))
                                        .child(dpad_btn(
                                            "fg-dpad-right",
                                            "→",
                                            GameInput::MoveRight,
                                        )),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_floating_empty_fallback(
        &self,
        kind: GlobalFloatingMediaKind,
        message: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.active_lang_id();
        let (icon, accent) = match kind {
            GlobalFloatingMediaKind::Music => (IconName::HubMusic, MUSIC_GREEN),
            GlobalFloatingMediaKind::Book => (IconName::HubBooks, BOOK_AMBER),
            GlobalFloatingMediaKind::Game => (IconName::HubGames, GAME_INDIGO),
        };
        div()
            .id("global-floating-fallback-full-view")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgb(0x12141A))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            )
            .child(tg_icon(icon, 36.0, accent))
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(rgb(0xF8FAFC))
                    .child(message.to_string()),
            )
            .child(
                div()
                    .id("floating-fallback-collapse-btn")
                    .cursor_pointer()
                    .px(px(16.0))
                    .py(px(7.0))
                    .rounded(px(999.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12))
                    .text_size(px(12.5))
                    .text_color(rgb(0xF8FAFC))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.floating_dock_collapse_to_edge(cx);
                        }),
                    )
                    .child(tr_str(lang, "收起", "Minimize")),
            )
            .into_any_element()
    }
}

fn blend_dark_atmosphere(accent_rgb: u32, weight: f32) -> u32 {
    let base_r = 0x16 as f32;
    let base_g = 0x18 as f32;
    let base_b = 0x1F as f32;
    let ar = ((accent_rgb >> 16) & 0xFF) as f32;
    let ag = ((accent_rgb >> 8) & 0xFF) as f32;
    let ab = (accent_rgb & 0xFF) as f32;
    let w = weight.clamp(0.0, 0.5);
    let r = (base_r * (1.0 - w) + ar * w).round() as u32;
    let g = (base_g * (1.0 - w) + ag * w).round() as u32;
    let b = (base_b * (1.0 - w) + ab * w).round() as u32;
    (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
}

fn resolve_cover_artwork_for_creation(
    ws: &crate::views::content_hub::ContentHubWorkspace,
    creation_id: Option<&str>,
    kind: GlobalFloatingMediaKind,
) -> CoverArtwork {
    if let Some(cid) = creation_id {
        if let Some(item) = ws.find_catalog_item(cid) {
            return item.cover.clone();
        }
        if let Some(own) = ws.find_my_creation(cid) {
            return own.cover.clone();
        }
        if let Some(ref d) = ws.selected_detail_creation {
            if d.creation_id == cid {
                return d.cover.clone();
            }
        }
    }
    match kind {
        GlobalFloatingMediaKind::Music => CoverArtwork {
            gradient_start_hex: "#07C160".to_string(),
            gradient_end_hex: "#0F172A".to_string(),
            accent_hex: "#22C55E".to_string(),
            icon_emoji: "♪".to_string(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        GlobalFloatingMediaKind::Book => CoverArtwork {
            gradient_start_hex: "#D97706".to_string(),
            gradient_end_hex: "#1C1917".to_string(),
            accent_hex: "#F59E0B".to_string(),
            icon_emoji: "📖".to_string(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        GlobalFloatingMediaKind::Game => CoverArtwork {
            gradient_start_hex: "#6366F1".to_string(),
            gradient_end_hex: "#111827".to_string(),
            accent_hex: "#818CF8".to_string(),
            icon_emoji: "🎮".to_string(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
    }
}

pub(crate) fn catalog_item_to_temp_creation(
    item: &gpui_telegram_proto::creations::PublicCatalogItemDto,
) -> UserCreationDto {
    let payload = item.payload.clone().unwrap_or_else(|| {
        gpui_telegram_proto::creations::CreationPayload::Book(
            gpui_telegram_proto::creations::BookPayload {
                author: item.author_display_name.clone(),
                series_name: None,
                series_index: None,
                blurb: item.summary.clone(),
                estimated_read_mins: 1,
                word_count: 0,
                chapters: Vec::new(),
            },
        )
    });
    let version = item.published_version.max(1);
    UserCreationDto {
        creation_id: item.creation_id.clone(),
        owner_user_id: item.owner_user_id,
        creator_bot_user_id: item.creator_bot_user_id,
        creator_chat_id: item.creator_chat_id,
        kind: item.kind,
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        summary: item.summary.clone(),
        author_display_name: item.author_display_name.clone(),
        language: item.language.clone(),
        genres: item.genres.clone(),
        tags: item.tags.clone(),
        cover: item.cover.clone(),
        age_rating: item.age_rating.clone(),
        payload,
        version,
        cloud_revision: 1,
        review_status: gpui_telegram_proto::creations::CreationReviewStatus::Published,
        visibility: gpui_telegram_proto::creations::CreationVisibility::Public,
        has_live_published_version: true,
        published_version: Some(version),
        rejection_reason: None,
        review_notes: None,
        submitted_at_ms: None,
        reviewed_at_ms: None,
        published_at_ms: Some(item.published_at_ms),
        created_at_ms: item.published_at_ms,
        updated_at_ms: item.updated_at_ms,
        deleted_at_ms: None,
        rating_avg: item.rating_avg,
        rating_count: item.rating_count,
        engagement_count: item.engagement_count,
        save_or_install_count: item.save_or_install_count,
        moderation_model: None,
        moderation_verdict: None,
    }
}

fn render_floating_book_block(
    block: &BookRichBlock,
    font_size: f32,
    text_fg: u32,
    secondary_fg: u32,
    accent_fg: u32,
    border_rgb: u32,
) -> AnyElement {
    match block {
        BookRichBlock::Heading { level, text } => {
            let scale = match level {
                1 => 1.5,
                2 => 1.28,
                _ => 1.12,
            };
            div()
                .pt(px(10.0))
                .pb(px(2.0))
                .text_size(px(font_size * scale))
                .font_weight(FontWeight::BOLD)
                .line_height(px(font_size * scale * 1.35))
                .text_color(rgb(text_fg))
                .child(text.clone())
                .into_any_element()
        }
        BookRichBlock::Paragraph { text } => div()
            .text_size(px(font_size))
            .line_height(px(font_size * 1.75))
            .text_color(rgb(text_fg))
            .child(text.clone())
            .into_any_element(),
        BookRichBlock::BlockQuote { text, attribution } => div()
            .my(px(6.0))
            .pl(px(14.0))
            .py(px(6.0))
            .border_l_2()
            .border_color(rgb(accent_fg))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(font_size * 0.96))
                    .line_height(px(font_size * 1.6))
                    .text_color(rgb(secondary_fg))
                    .child(format!("“{text}”")),
            )
            .when_some(attribution.clone(), |el, attr| {
                el.child(
                    div()
                        .text_size(px((font_size * 0.82).max(11.0)))
                        .text_color(rgb(secondary_fg))
                        .child(format!("— {attr}")),
                )
            })
            .into_any_element(),
        BookRichBlock::Callout { title, text } => div()
            .my(px(6.0))
            .p(px(14.0))
            .rounded(px(10.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(accent_fg, 0.10))
            .border_1()
            .border_color(TdesktopThemePalette::rgba_with_alpha(accent_fg, 0.25))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px((font_size * 0.92).max(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(accent_fg))
                    .child(title.clone()),
            )
            .child(
                div()
                    .text_size(px(font_size * 0.92))
                    .line_height(px(font_size * 1.55))
                    .text_color(rgb(text_fg))
                    .child(text.clone()),
            )
            .into_any_element(),
        BookRichBlock::Illustration {
            caption,
            palette_hex,
            ..
        } => {
            let tint = palette_hex
                .as_deref()
                .map(|h| parse_hex_color(h, accent_fg))
                .unwrap_or(accent_fg);
            div()
                .my(px(8.0))
                .w_full()
                .rounded(px(12.0))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(border_rgb))
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .h(px(120.0))
                        .bg(linear_gradient(
                            135.0,
                            linear_color_stop(rgb(tint), 0.0),
                            linear_color_stop(rgb(0x1C1C1E), 1.0),
                        ))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(IconName::HubBooks, 32.0, 0xFFFFFF)),
                )
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .text_size(px(12.0))
                        .text_color(rgb(secondary_fg))
                        .child(caption.clone()),
                )
                .into_any_element()
        }
        BookRichBlock::Divider => div()
            .my(px(12.0))
            .w_full()
            .flex()
            .justify_center()
            .child(div().w(px(120.0)).h(px(1.0)).bg(rgb(border_rgb)))
            .into_any_element(),
    }
}

/// Pure transition helper exported for unit testing and cross-module callers.
pub fn global_floating_dock_allows_occlusion(dock: &GlobalFloatingDockState) -> bool {
    dock.is_full_view()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activate_sample(
        dock: &mut GlobalFloatingDockState,
        kind: GlobalFloatingMediaKind,
        id: &str,
        mode: GlobalFloatingDockMode,
    ) {
        dock.activate_session(
            kind,
            id,
            (kind == GlobalFloatingMediaKind::Music).then(|| format!("{id}_tr1")),
            format!("Title {id}"),
            format!("Sub {id}"),
            "♪",
            "#07C160",
            "#0F172A",
            "#22C55E",
            None,
            mode,
        );
    }

    #[std::prelude::v1::test]
    fn music_three_state_lifecycle_and_escape() {
        let mut dock = GlobalFloatingDockState::new();
        assert_eq!(dock.mode, GlobalFloatingDockMode::Hidden);
        assert!(!dock.is_visible());
        assert!(!dock.handle_escape());

        // Hidden -> EdgeButton on Play
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Music,
            "music_1",
            GlobalFloatingDockMode::EdgeButton,
        );
        assert!(dock.is_visible());
        assert!(dock.is_edge_button());
        assert!(!global_floating_dock_allows_occlusion(&dock));
        assert!(dock.is_same_active_session(GlobalFloatingMediaKind::Music, "music_1"));
        assert!(!dock.is_same_active_session(GlobalFloatingMediaKind::Book, "music_1"));

        // EdgeButton -> ExpandedBar
        assert!(dock.expand_from_edge());
        assert!(dock.is_expanded_bar());
        assert!(!dock.expand_from_edge());

        // ExpandedBar -> FullView
        assert!(dock.open_full_view());
        assert!(dock.is_full_view());
        assert!(global_floating_dock_allows_occlusion(&dock));

        // Escape: FullView -> EdgeButton (playback remains active!)
        assert!(dock.handle_escape());
        assert!(dock.is_edge_button());
        assert!(dock.is_playing_or_active);
        assert!(!global_floating_dock_allows_occlusion(&dock));

        // EdgeButton -> ExpandedBar -> Escape -> EdgeButton
        assert!(dock.expand_from_edge());
        assert!(dock.handle_escape());
        assert!(dock.is_edge_button());
        assert!(!dock.handle_escape());

        // Dismiss -> Hidden
        assert!(dock.dismiss().is_none());
        assert_eq!(dock.mode, GlobalFloatingDockMode::Hidden);
        assert!(!dock.is_visible());
        assert!(dock.kind.is_none());
        assert!(dock.active_item_id.is_none());
    }

    #[std::prelude::v1::test]
    fn book_three_state_lifecycle() {
        let mut dock = GlobalFloatingDockState::new();
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Book,
            "book_42",
            GlobalFloatingDockMode::EdgeButton,
        );
        assert_eq!(dock.kind, Some(GlobalFloatingMediaKind::Book));
        assert!(dock.is_edge_button());

        assert!(dock.expand_from_edge());
        assert!(dock.is_expanded_bar());

        assert!(dock.open_full_view());
        assert!(dock.is_full_view());

        assert!(dock.collapse_to_edge());
        assert!(dock.is_edge_button());

        assert!(dock.dismiss().is_none());
        assert_eq!(dock.mode, GlobalFloatingDockMode::Hidden);
    }

    #[std::prelude::v1::test]
    fn game_three_state_lifecycle_and_kind_switch_resets_music_drawers() {
        let mut dock = GlobalFloatingDockState::new();
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Music,
            "music_9",
            GlobalFloatingDockMode::FullView,
        );
        dock.music_lyrics_open = true;
        dock.music_queue_open = true;

        // Switching to Game clears music-only drawer toggles
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Game,
            "com.fabushi.snake",
            GlobalFloatingDockMode::EdgeButton,
        );
        dock.game_target = Some(FloatingGameTarget::InstalledFapp {
            app_id: "com.fabushi.snake".to_string(),
            version: Some("1.0.0".to_string()),
        });
        assert!(!dock.music_lyrics_open);
        assert!(!dock.music_queue_open);
        assert!(dock.is_edge_button());
        assert!(dock.expand_from_edge());
        assert!(dock.open_full_view());
        assert!(dock.is_full_view());
        assert!(dock.collapse_to_edge());
        assert!(dock.is_edge_button());

        assert!(dock.dismiss().is_none());
        assert_eq!(dock.mode, GlobalFloatingDockMode::Hidden);
        assert!(dock.game_target.is_none());
    }

    #[std::prelude::v1::test]
    fn activate_with_hidden_mode_clamps_to_edge_button() {
        let mut dock = GlobalFloatingDockState::new();
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Music,
            "music_clamp",
            GlobalFloatingDockMode::Hidden,
        );
        assert_eq!(dock.mode, GlobalFloatingDockMode::EdgeButton);
        assert!(dock.is_visible());
    }

    #[std::prelude::v1::test]
    fn resolve_host_surface_mounts_in_tab_page_never_left_sidebar() {
        // Chats + right tabbed side panel open (e.g. `动态` tab) -> UnifiedSidePanel
        assert_eq!(
            resolve_floating_dock_host_surface(true, true, true, true),
            FloatingDockHostSurface::UnifiedSidePanel
        );
        // Maximized right tabbed side panel (chat pane hidden) -> UnifiedSidePanel
        assert_eq!(
            resolve_floating_dock_host_surface(true, true, true, false),
            FloatingDockHostSurface::UnifiedSidePanel
        );
        // Chats with right tabbed side panel closed -> ChatColumn (still right of left rail + chat list)
        assert_eq!(
            resolve_floating_dock_host_surface(true, false, false, true),
            FloatingDockHostSurface::ChatColumn
        );
        // Chats maximized showing bot chat -> ChatColumn
        assert_eq!(
            resolve_floating_dock_host_surface(true, false, false, true),
            FloatingDockHostSurface::ChatColumn
        );
        // Standalone `动态` (Community), ContentHub, Browser, Scenes, OpenBot -> WorkspaceCard
        assert_eq!(
            resolve_floating_dock_host_surface(false, false, false, false),
            FloatingDockHostSurface::WorkspaceCard
        );
        assert_eq!(
            resolve_floating_dock_host_surface(false, true, true, false),
            FloatingDockHostSurface::WorkspaceCard
        );
        // Degenerate Chats state with neither side panel nor chat pane -> WorkspaceCard fallback
        assert_eq!(
            resolve_floating_dock_host_surface(true, false, false, false),
            FloatingDockHostSurface::WorkspaceCard
        );
    }

    #[std::prelude::v1::test]
    fn layout_metrics_adapt_for_docked_wide_and_maximized_tab_pages() {
        // Narrow docked side panel (`380px`): compact full view, horizontal bar fits with 12px margins
        let docked = compute_floating_dock_layout_metrics(380.0, false);
        assert!(docked.compact_full_view);
        assert!((docked.bottom_inset_px - 18.0).abs() < f32::EPSILON);
        assert!((docked.bar_max_width_px - 356.0).abs() < f32::EPSILON);

        // Wide standalone `动态` / workspace card (`960px`): non-compact, capped 520px horizontal bar
        let wide = compute_floating_dock_layout_metrics(960.0, false);
        assert!(!wide.compact_full_view);
        assert!((wide.bottom_inset_px - 18.0).abs() < f32::EPSILON);
        assert!((wide.bar_max_width_px - 520.0).abs() < f32::EPSILON);

        // Maximized side panel (`900px`) clears bottom `floating_bot_dock` (`bottom: 20px, h: 52px`)
        let maximized = compute_floating_dock_layout_metrics(900.0, true);
        assert!(!maximized.compact_full_view);
        assert!((maximized.bottom_inset_px - 84.0).abs() < f32::EPSILON);
        assert!((maximized.bar_max_width_px - 520.0).abs() < f32::EPSILON);

        // Ultra-narrow clamps bar min width to 260px
        let ultra_narrow = compute_floating_dock_layout_metrics(240.0, false);
        assert!(ultra_narrow.compact_full_view);
        assert!((ultra_narrow.bar_max_width_px - 260.0).abs() < f32::EPSILON);

        // Zero / non-finite fallback produces safe defaults
        for bad_w in [0.0_f32, -50.0, f32::NAN, f32::INFINITY] {
            let fallback = compute_floating_dock_layout_metrics(bad_w, false);
            assert!((fallback.host_width_px - 0.0).abs() < f32::EPSILON);
            assert!(!fallback.compact_full_view);
            assert!((fallback.bar_max_width_px - 420.0).abs() < f32::EPSILON);
        }
    }

    #[std::prelude::v1::test]
    fn music_three_stage_flow_fab_bar_fullview_and_step_back() {
        let mut dock = GlobalFloatingDockState::new();
        // Stage 1: Floating button inside tab page
        activate_sample(
            &mut dock,
            GlobalFloatingMediaKind::Music,
            "music_stage_flow",
            GlobalFloatingDockMode::EdgeButton,
        );
        assert!(dock.is_edge_button());
        assert!(!global_floating_dock_allows_occlusion(&dock));

        // Stage 1 -> Stage 2: Click floating button expands horizontal bar
        assert!(dock.expand_from_edge());
        assert!(dock.is_expanded_bar());
        assert!(!global_floating_dock_allows_occlusion(&dock));

        // Stage 2 -> Stage 3: Click horizontal bar opens standard full music player
        assert!(dock.open_full_view());
        assert!(dock.is_full_view());
        assert!(global_floating_dock_allows_occlusion(&dock));

        // Step back to Stage 2 horizontal bar -> then collapse to Stage 1 FAB
        dock.mode = GlobalFloatingDockMode::ExpandedBar;
        assert!(dock.is_expanded_bar());
        assert!(dock.collapse_to_edge());
        assert!(dock.is_edge_button());

        // Re-expand to FullView and verify Escape folds cleanly back to Stage 1 FAB
        assert!(dock.expand_from_edge());
        assert!(dock.open_full_view());
        assert!(dock.handle_escape());
        assert!(dock.is_edge_button());
        assert!(dock.is_playing_or_active);
    }
}
