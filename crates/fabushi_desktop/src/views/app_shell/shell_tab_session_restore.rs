#![forbid(unsafe_code)]
//! Startup restore, lazy & parked per-chat hydration, and occlusion-safe surface hydration
//! for `AppShell`.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use gpui::Context;

use crate::components::bots::bot_attach_web_view::{BotAttachWebView, MiniAppPresentationMode};
use crate::views::app_shell::shell_bot_fusion::{
    OpenBotRightSidePanelState, ShellBotFusionState, WorkspaceCustomTab, WorkspaceCustomTabKind,
    resolve_user_home_dir,
};
use crate::views::app_shell::shell_floating_tabs::{
    ChatFloatingWindow, FloatingTabContent, SidePanelMiniAppTab,
};
use crate::views::app_shell::shell_state::GlobalFloatingDockMode;
use crate::views::app_shell::tab_session_store::{
    PersistedCustomTab, PersistedCustomTabKind, PersistedFloatingTabContent,
    PersistedFloatingWindow, PersistedMiniAppTab, PersistedMiniAppTabKind, PersistedRightSidePanel,
    load_workspace_tab_session, serialize_workspace_tab_session_canonical,
};
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::side_panel::{SideFilePreviewKind, SideFileTab, SidePanelPaneKind};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

const FILE_PREVIEW_MAX_BYTES: u64 = 8 * 1024;
const FILE_PREVIEW_MAX_LINES: usize = 40;

fn infer_file_preview_kind(path: &Path) -> SideFilePreviewKind {
    if path.is_dir() {
        return SideFilePreviewKind::Folder;
    }
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("md" | "markdown" | "mdx") => SideFilePreviewKind::Markdown,
        Some("csv" | "tsv" | "xls" | "xlsx" | "ods") => SideFilePreviewKind::Spreadsheet,
        Some("doc" | "docx" | "pdf" | "rtf" | "odt") => SideFilePreviewKind::Document,
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "mp3" | "wav" | "ogg"
            | "mp4" | "mov" | "webm") => SideFilePreviewKind::Media,
        _ => SideFilePreviewKind::Code,
    }
}

fn read_file_preview_lines(path: &Path, kind: SideFilePreviewKind) -> Vec<String> {
    if !matches!(kind, SideFilePreviewKind::Code | SideFilePreviewKind::Markdown | SideFilePreviewKind::Spreadsheet)
        || !path.is_file()
    {
        return Vec::new();
    }
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    if file.take(FILE_PREVIEW_MAX_BYTES).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    String::from_utf8_lossy(&buf).lines().take(FILE_PREVIEW_MAX_LINES).map(str::to_string).collect()
}

fn build_restored_custom_tab(
    bot_fusion: &mut ShellBotFusionState,
    persisted: &PersistedCustomTab,
    is_zh: bool,
) -> WorkspaceCustomTab {
    let (seq, id) = bot_fusion.reserve_custom_tab_id(Some(&persisted.id));
    let mut bot_doc = None;
    let (kind, body, slides, active_slide_idx, terminal_cwd) = match &persisted.kind {
        PersistedCustomTabKind::Page { body } => (
            WorkspaceCustomTabKind::Page,
            body.clone(),
            Vec::new(),
            0,
            resolve_user_home_dir(),
        ),
        PersistedCustomTabKind::BotMarkdownDoc {
            bot_user_id,
            bot_name,
            bot_handle,
            doc_kind,
            body,
        } => {
            bot_doc = Some(
                crate::views::app_shell::side_panel_markdown_editor::BotBoundMarkdownDoc {
                    bot_user_id: *bot_user_id,
                    bot_name: bot_name.clone(),
                    bot_handle: bot_handle.clone(),
                    doc_kind: *doc_kind,
                    file_path: None,
                    dirty: false,
                    last_saved_at_ms: chrono::Utc::now().timestamp_millis(),
                    last_synced_disk_content: body.clone(),
                    preview_mode: false,
                    more_menu_open: false,
                },
            );
            (
                WorkspaceCustomTabKind::Page,
                body.clone(),
                Vec::new(),
                0,
                String::new(),
            )
        }
        PersistedCustomTabKind::Terminal { cwd } => {
            let valid_cwd = cwd
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty() && Path::new(p).is_dir())
                .map(str::to_string)
                .unwrap_or_else(resolve_user_home_dir);
            (
                WorkspaceCustomTabKind::Terminal,
                String::new(),
                Vec::new(),
                0,
                valid_cwd,
            )
        }
        PersistedCustomTabKind::Presentation {
            slides,
            active_slide_idx,
        } => {
            let mut restored_slides = slides.clone();
            if restored_slides.is_empty() {
                restored_slides = WorkspaceCustomTab::new(
                    id.clone(),
                    WorkspaceCustomTabKind::Presentation,
                    seq,
                    is_zh,
                    resolve_user_home_dir(),
                )
                .slides;
            }
            let clamped = (*active_slide_idx).min(restored_slides.len().saturating_sub(1));
            (
                WorkspaceCustomTabKind::Presentation,
                String::new(),
                restored_slides,
                clamped,
                resolve_user_home_dir(),
            )
        }
    };
    let title = if let Some(ref d) = bot_doc {
        if persisted.title.trim().is_empty() {
            d.doc_kind.file_name().to_string()
        } else {
            persisted.title.clone()
        }
    } else if persisted.title.trim().is_empty() {
        kind.default_title(seq, is_zh)
    } else {
        persisted.title.clone()
    };
    let doc_editor =
        crate::views::app_shell::side_panel_markdown_editor::SidePanelDocEditorRuntime::new(
            body.len(),
        );
    WorkspaceCustomTab {
        id,
        kind,
        title,
        body,
        slides,
        active_slide_idx,
        terminal_cwd,
        terminal_input: String::new(),
        terminal_output: Vec::new(),
        terminal_running: false,
        bot_doc,
        doc_editor,
    }
}

impl AppShell {
    fn restore_persisted_miniapp_tab(
        &mut self,
        persisted: &PersistedMiniAppTab,
        owner_chat_id: Option<u64>,
        presentation_mode: MiniAppPresentationMode,
        hide_native: bool,
        cx: &mut Context<Self>,
    ) -> Option<SidePanelMiniAppTab> {
        let owner = owner_chat_id.or(persisted.source_chat_id);
        let pref_id = Some(persisted.instance_id.as_str());
        match &persisted.kind {
            PersistedMiniAppTabKind::OfflineFapp { app_id } => self.restore_persisted_fapp_plugin_tab(
                app_id, pref_id, owner, presentation_mode, hide_native, cx,
            ),
            PersistedMiniAppTabKind::HostedUrl { app_id, url, .. } => self.restore_persisted_hosted_url_tab(
                app_id, Some(url.as_str()), pref_id, owner, presentation_mode, hide_native, cx,
            ),
            PersistedMiniAppTabKind::OnlineBotMiniApp {
                bot_username, short_name, app_id, custom_url, launch_mode, start_param,
            } => self.restore_persisted_online_miniapp_tab(
                bot_username,
                short_name,
                app_id.as_deref(),
                &persisted.app_title,
                custom_url.as_deref(),
                BotAttachWebView::parse_persisted_launch_mode(launch_mode.as_deref()),
                start_param.clone(),
                pref_id,
                owner,
                presentation_mode,
                hide_native,
                cx,
            ),
        }
    }

    fn build_hydrated_right_side_panel(
        &mut self,
        persisted: &PersistedRightSidePanel,
        owner_chat_id: Option<u64>,
        force_hide_native: bool,
        cx: &mut Context<Self>,
    ) -> OpenBotRightSidePanelState {
        let is_zh = self.theme_state.is_chinese_locale;
        let mut restored_miniapps = Vec::with_capacity(persisted.miniapp_tabs.len());
        for pm in &persisted.miniapp_tabs {
            let is_active =
                persisted.active_miniapp_tab_id.as_deref() == Some(pm.instance_id.as_str());
            let hide_native = force_hide_native || !is_active;
            if let Some(tab) = self.restore_persisted_miniapp_tab(
                pm,
                owner_chat_id,
                MiniAppPresentationMode::SidePanel,
                hide_native,
                cx,
            ) {
                restored_miniapps.push(tab);
            }
        }
        let restored_customs: Vec<WorkspaceCustomTab> = persisted
            .custom_tabs
            .iter()
            .map(|pc| build_restored_custom_tab(&mut self.bot_fusion, pc, is_zh))
            .collect();

        let mut panel = OpenBotRightSidePanelState::default();
        panel.state.open = persisted.open;
        panel.state.width_px = persisted.width_px;
        panel.state.lower_share = persisted.lower_share as f64;
        panel.state.maximized = persisted.maximized;
        panel.user_resized_width = persisted.user_resized_width;
        panel.pre_fullscreen_width_px = persisted.pre_fullscreen_width_px;
        panel.full_view_showing_bot = persisted.full_view_showing_bot;
        panel.full_view_bot_dock_mode = persisted.full_view_bot_dock_mode.into();
        panel.open_tabs = persisted.open_tabs.clone();
        panel.active_top_tab = persisted.active_top_tab;
        panel.split_bottom_pane = persisted.split_bottom_pane;
        panel.browser_page_tabs_shown = persisted.browser_page_tabs_shown;

        let live_browser_ids: HashSet<String> = self
            .browser_workspace
            .as_ref()
            .map(|bw| bw.read(cx).session.tabs.iter().map(|t| t.id.clone()).collect())
            .unwrap_or_default();
        let detached_ids = self.floating_tabs.detached_browser_tab_ids();
        panel.browser_tab_ids = persisted
            .browser_tab_ids
            .iter()
            .filter(|id| live_browser_ids.contains(*id) && !detached_ids.contains(*id))
            .cloned()
            .collect();
        if panel.browser_tab_ids.len() > 1 {
            panel.browser_page_tabs_shown = true;
        }
        panel.active_browser_tab_id = persisted
            .active_browser_tab_id
            .clone()
            .filter(|id| panel.browser_tab_ids.iter().any(|b| b == id))
            .or_else(|| panel.browser_tab_ids.last().cloned());

        let mut browser_was_active_top = false;
        if panel.browser_tab_ids.is_empty() {
            browser_was_active_top = panel.active_top_tab == Some(SidePanelPaneKind::Browser);
            panel.open_tabs.retain(|&p| p != SidePanelPaneKind::Browser);
            if browser_was_active_top {
                panel.active_top_tab = None;
            }
            if panel.split_bottom_pane == Some(SidePanelPaneKind::Browser) {
                panel.split_bottom_pane = None;
            }
        }

        let mut restored_files = Vec::new();
        for (idx, raw_path) in persisted.files_open_paths.iter().enumerate() {
            let path = Path::new(raw_path);
            if !path.exists() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(raw_path.as_str())
                .to_string();
            let kind = infer_file_preview_kind(path);
            let preview_lines = read_file_preview_lines(path, kind);
            restored_files.push(SideFileTab {
                id: format!("file-restored-{}", idx + 1),
                name,
                path: raw_path.clone(),
                kind,
                preview_lines,
            });
        }
        if !restored_files.is_empty() {
            let active_id = persisted
                .files_active_path
                .as_deref()
                .and_then(|ap| restored_files.iter().find(|t| t.path == ap))
                .map(|t| t.id.clone())
                .or_else(|| restored_files.first().map(|t| t.id.clone()));
            let folder = active_id
                .as_deref()
                .and_then(|aid| restored_files.iter().find(|t| t.id == aid))
                .and_then(|t| Path::new(&t.path).parent())
                .and_then(|p| p.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| panel.state.files.current_folder.clone());
            panel.state.files.tabs = restored_files;
            panel.state.files.active_tab_id = active_id;
            panel.state.files.current_folder = folder;
        }

        panel.miniapp_tabs = restored_miniapps;
        panel.custom_tabs = restored_customs;
        panel.miniapp_tab_seq = self.bot_fusion.global_miniapp_tab_seq;
        panel.custom_tab_seq = self.bot_fusion.global_custom_tab_seq;

        let mut active_miniapp = persisted
            .active_miniapp_tab_id
            .clone()
            .filter(|id| panel.miniapp_tabs.iter().any(|t| &t.instance_id == id));
        let mut active_custom = persisted
            .active_custom_tab_id
            .clone()
            .filter(|id| panel.custom_tabs.iter().any(|t| &t.id == id));
        let mut active_top = panel.active_top_tab.filter(|p| panel.open_tabs.contains(p));

        if persisted.active_miniapp_tab_id.is_some() && active_miniapp.is_none() {
            if let Some(first_m) = panel.miniapp_tabs.first() {
                active_miniapp = Some(first_m.instance_id.clone());
            } else if let Some(first_c) = panel.custom_tabs.first() {
                active_custom = Some(first_c.id.clone());
            } else {
                active_top = panel.open_tabs.first().copied();
            }
        } else if browser_was_active_top
            && active_miniapp.is_none()
            && active_custom.is_none()
            && active_top.is_none()
        {
            if let Some(first_pane) = panel.open_tabs.first().copied() {
                active_top = Some(first_pane);
            } else if let Some(bot) = panel.split_bottom_pane.take() {
                if !panel.open_tabs.contains(&bot) {
                    panel.open_tabs.push(bot);
                }
                active_top = Some(bot);
            } else if let Some(first_m) = panel.miniapp_tabs.first() {
                active_miniapp = Some(first_m.instance_id.clone());
            } else if let Some(first_c) = panel.custom_tabs.first() {
                active_custom = Some(first_c.id.clone());
            }
        }
        if active_miniapp.is_some() {
            active_custom = None;
            active_top = None;
            panel.split_bottom_pane = None;
        } else if active_custom.is_some() {
            active_top = None;
            panel.split_bottom_pane = None;
        }
        if panel.split_bottom_pane == active_top {
            panel.split_bottom_pane = None;
        }
        panel.active_miniapp_tab_id = active_miniapp;
        panel.active_custom_tab_id = active_custom;
        panel.active_top_tab = active_top;
        panel.sync_active_splits();
        panel
    }

    fn hydrate_right_side_panel(
        &mut self,
        persisted: &PersistedRightSidePanel,
        owner_chat_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let prev_suppress = self.tab_session.suppress_persist;
        self.tab_session.suppress_persist = true;

        let has_modal = self.has_browser_visual_occlusion_overlay(cx);
        let occluded = has_modal
            || self.active_panel != ActiveWorkspacePanel::Chats
            || !persisted.open
            || persisted.full_view_showing_bot;
        let panel = self.build_hydrated_right_side_panel(persisted, owner_chat_id, occluded, cx);

        let feed_pane_present = panel.open_tabs.contains(&SidePanelPaneKind::Feed)
            || panel.split_bottom_pane == Some(SidePanelPaneKind::Feed);
        let active_terminal = panel
            .active_custom_tab()
            .filter(|t| t.kind == WorkspaceCustomTabKind::Terminal)
            .map(|t| (t.id.clone(), t.title.clone()));
        let active_browser_sync = (panel.active_top_tab == Some(SidePanelPaneKind::Browser)
            || panel.split_bottom_pane == Some(SidePanelPaneKind::Browser))
        .then(|| {
            panel
                .active_browser_tab_id
                .clone()
                .map(|tid| (tid, panel.browser_page_tabs_shown))
        })
        .flatten();

        self.bot_fusion.side_panel = panel;

        let is_legacy_modal = self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
            ov.read(cx).presentation_mode == MiniAppPresentationMode::ModalSheet
        });
        if !is_legacy_modal {
            self.miniapps.miniapp_overlay = self
                .bot_fusion
                .side_panel
                .active_miniapp_tab()
                .map(|t| t.webview.clone());
        }
        self.sync_unified_side_panel_flags(cx);

        if feed_pane_present {
            let _ = self.ensure_community_workspace_background(cx);
            let _ = self.apply_deferred_moments_if_present(cx);
        }

        if let Some((tid, page_tabs_shown)) = active_browser_sync {
            if let Some(bw) = self.browser_workspace.clone() {
                let in_full_browser = self.active_panel == ActiveWorkspacePanel::Browser;
                bw.update(cx, |w, wcx| {
                    if !in_full_browser {
                        let _ = w.activate_tab(&tid, wcx);
                        w.session.page_tabs_shown = page_tabs_shown;
                    }
                    if occluded {
                        w.set_side_panel_occluded(true, wcx);
                        w.set_side_panel_preview_active(false, wcx);
                        if has_modal {
                            w.set_occluded(true, wcx);
                        }
                        if has_modal || !in_full_browser {
                            w.set_native_webview_hidden(true);
                        }
                    } else {
                        w.set_side_panel_occluded(false, wcx);
                        w.set_side_panel_preview_active(true, wcx);
                    }
                    wcx.notify();
                });
            }
        } else if let Some(bw) = self.browser_workspace.clone() {
            bw.update(cx, |w, wcx| w.set_side_panel_preview_active(false, wcx));
        }
        self.sync_side_browser_pane_from_workspace(cx);

        if !occluded {
            if let Some((tid, title)) = active_terminal {
                if !self.bot_fusion.side_terminal_sessions.contains_key(&tid) {
                    self.spawn_side_panel_pty_terminal(&tid, &title, cx);
                }
            }
        }
        self.tab_session.suppress_persist = prev_suppress;
    }

    fn sync_restored_native_webview_occlusion(&mut self, cx: &mut Context<Self>) {
        let globally_occluded = self.has_browser_visual_occlusion_overlay(cx)
            || self.active_panel != ActiveWorkspacePanel::Chats;
        let side_visible = !globally_occluded
            && self.bot_fusion.side_panel.state.open
            && !self.bot_fusion.side_panel.full_view_showing_bot;
        let active_side_id = self.bot_fusion.side_panel.active_miniapp_tab_id.clone();

        for tab in &self.bot_fusion.side_panel.miniapp_tabs {
            let keep_visible =
                side_visible && active_side_id.as_deref() == Some(tab.instance_id.as_str());
            if !keep_visible {
                tab.webview.update(cx, |w, _| w.apply_restored_hidden_state(true));
            }
        }
        for parked in self.bot_fusion.side_panel_by_chat.values() {
            for tab in &parked.miniapp_tabs {
                tab.webview.update(cx, |w, _| w.apply_restored_hidden_state(true));
            }
        }
        let active_cid = self.bot_fusion.active_side_panel_chat_id;
        for fw in &self.floating_tabs.windows {
            if let FloatingTabContent::MiniApp(ref tab) = fw.content {
                let keep_visible =
                    !globally_occluded && !fw.collapsed && active_cid == Some(fw.bound_chat_id);
                if !keep_visible {
                    tab.webview.update(cx, |w, _| w.apply_restored_hidden_state(true));
                }
            }
        }
    }

    fn hydrate_deferred_floating_windows_into_state(
        &mut self,
        chat_id: u64,
        windows: Vec<PersistedFloatingWindow>,
        force_hide_native: bool,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.theme_state.is_chinese_locale;
        let occluded = force_hide_native
            || self.has_browser_visual_occlusion_overlay(cx)
            || self.active_panel != ActiveWorkspacePanel::Chats;
        let live_browser_ids: HashSet<String> = self
            .browser_workspace
            .as_ref()
            .map(|bw| bw.read(cx).session.tabs.iter().map(|t| t.id.clone()).collect())
            .unwrap_or_default();
        for pw in windows {
            let hide_native = occluded || pw.collapsed;
            let content = match &pw.content {
                PersistedFloatingTabContent::MiniApp(pm) => self
                    .restore_persisted_miniapp_tab(
                        pm,
                        Some(chat_id),
                        MiniAppPresentationMode::FloatingWindow,
                        hide_native,
                        cx,
                    )
                    .map(FloatingTabContent::MiniApp),
                PersistedFloatingTabContent::BrowserTab { tab_id, title, url } => {
                    live_browser_ids.contains(tab_id).then(|| FloatingTabContent::BrowserTab {
                        tab_id: tab_id.clone(),
                        title: title.clone(),
                        url: url.clone(),
                    })
                }
                PersistedFloatingTabContent::CustomTab(pc) => Some(FloatingTabContent::CustomTab(
                    build_restored_custom_tab(&mut self.bot_fusion, pc, is_zh),
                )),
                PersistedFloatingTabContent::SidePane(pane) => {
                    Some(FloatingTabContent::SidePane(*pane))
                }
            };
            if let Some(content) = content {
                self.floating_tabs.insert_restored_window(ChatFloatingWindow {
                    id: pw.id,
                    bound_chat_id: chat_id,
                    content,
                    pos_x: pw.pos_x,
                    pos_y: pw.pos_y,
                    width: pw.width,
                    height: pw.height,
                    z_order: pw.z_order,
                    collapsed: pw.collapsed,
                });
            }
        }
    }

    /// Drains any remaining deferred floating windows for `chat_id` into `self.floating_tabs`
    /// even when `side_panel_by_chat` already held a parked entry for `chat_id`.
    pub(crate) fn hydrate_deferred_floating_windows_for_chat_if_needed(
        &mut self,
        chat_id: u64,
        force_hide_native: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(windows) = self.tab_session.deferred_floating_by_chat.remove(&chat_id) else {
            return false;
        };
        let prev_suppress = self.tab_session.suppress_persist;
        self.tab_session.suppress_persist = true;
        self.hydrate_deferred_floating_windows_into_state(chat_id, windows, force_hide_native, cx);
        self.sync_restored_native_webview_occlusion(cx);
        self.tab_session.suppress_persist = prev_suppress;
        true
    }

    /// Hydrates a deferred background chat into `self.bot_fusion.side_panel_by_chat` (with all
    /// native surfaces hidden) and drains its deferred floating windows BEFORE any background
    /// mutation via `side_panel_for_chat_mut(chat_id)` so deferred tabs are never wiped or orphaned.
    pub(crate) fn hydrate_deferred_chat_into_parked_if_needed(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.bot_fusion.active_side_panel_chat_id == Some(chat_id) {
            let _ = self.hydrate_deferred_chat_workspace_if_needed(chat_id, cx);
            return;
        }
        let deferred_side = self.tab_session.deferred_side_panels_by_chat.remove(&chat_id);
        let deferred_floats = self.tab_session.deferred_floating_by_chat.remove(&chat_id);
        if deferred_side.is_none() && deferred_floats.is_none() {
            return;
        }
        let prev_suppress = self.tab_session.suppress_persist;
        self.tab_session.suppress_persist = true;
        if let Some(windows) = deferred_floats {
            self.hydrate_deferred_floating_windows_into_state(chat_id, windows, true, cx);
        }
        if let Some(ref persisted_side) = deferred_side {
            let has_live_tabs = self
                .bot_fusion
                .side_panel_by_chat
                .get(&chat_id)
                .is_some_and(OpenBotRightSidePanelState::has_any_workspace_tabs);
            if !has_live_tabs {
                let panel =
                    self.build_hydrated_right_side_panel(persisted_side, Some(chat_id), true, cx);
                self.bot_fusion.side_panel_by_chat.insert(chat_id, panel);
            }
        }
        self.sync_restored_native_webview_occlusion(cx);
        self.tab_session.suppress_persist = prev_suppress;
    }

    /// Lazily hydrates a single chat's deferred docked side-panel tabs and floating windows
    /// when the user (or startup cache hydration) activates `chat_id`.
    pub(crate) fn hydrate_deferred_chat_workspace_if_needed(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let deferred_side = self.tab_session.deferred_side_panels_by_chat.remove(&chat_id);
        let deferred_floats = self.tab_session.deferred_floating_by_chat.remove(&chat_id);
        if deferred_side.is_none() && deferred_floats.is_none() {
            return false;
        }
        let prev_suppress = self.tab_session.suppress_persist;
        self.tab_session.suppress_persist = true;
        if let Some(windows) = deferred_floats {
            self.hydrate_deferred_floating_windows_into_state(chat_id, windows, false, cx);
        }
        if let Some(ref persisted_side) = deferred_side {
            self.hydrate_right_side_panel(persisted_side, Some(chat_id), cx);
        }
        self.sync_restored_native_webview_occlusion(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.tab_session.suppress_persist = prev_suppress;
        cx.notify();
        true
    }

    fn restore_active_workspace_panel(&mut self, panel: ActiveWorkspacePanel, cx: &mut Context<Self>) {
        match panel {
            ActiveWorkspacePanel::Chats | ActiveWorkspacePanel::Calls | ActiveWorkspacePanel::Settings => {
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
            }
            ActiveWorkspacePanel::Browser => {
                let bw = self.open_browser_workspace(cx);
                if self.has_browser_visual_occlusion_overlay(cx) {
                    self.occlude_browser_for_overlay(cx);
                    bw.update(cx, |w, _| w.set_native_webview_hidden(true));
                }
            }
            ActiveWorkspacePanel::Community => {
                let _ = self.open_community_workspace(cx);
            }
            ActiveWorkspacePanel::Scenes => {
                let _ = self.open_moments_vertical_tab(
                    crate::views::community::MomentsFeedTab::CodeScenes,
                    cx,
                );
            }
            ActiveWorkspacePanel::OpenBot => {
                let _ = self.open_openbot_workspace(cx);
            }
            ActiveWorkspacePanel::ContentHub(section) => {
                if !self.overlays.login_modal_open && !self.overlays.is_passcode_locked {
                    self.switch_to_content_hub(section, cx);
                } else {
                    self.active_panel = ActiveWorkspacePanel::ContentHub(section);
                    self.content_hub.update(cx, |h, hcx| {
                        h.set_section(section);
                        hcx.notify();
                    });
                    self.sync_apple_sidebar_to_active_panel(cx);
                }
            }
            ActiveWorkspacePanel::RemoteComputers => self.open_remote_computers_hub(cx),
            ActiveWorkspacePanel::TaskCenter => {
                self.active_panel = ActiveWorkspacePanel::TaskCenter;
                self.sync_nav_rail_destination_silent(NavDestination::TaskCenter, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
            }
            ActiveWorkspacePanel::McpTools => {
                self.active_panel = ActiveWorkspacePanel::McpTools;
                self.sync_nav_rail_destination_silent(NavDestination::McpTools, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
            }
            ActiveWorkspacePanel::OrcaBots => self.open_orca_bots_workspace(cx),
            ActiveWorkspacePanel::OrcaIde => self.open_orca_ide_workspace(cx),
        }
    }

    /// Loads and restores `<dir>/fabushi-workspace-tabs-v1.json` in strict dependency order,
    /// pre-bumping global ID sequences across all chats, lazily parking inactive chats, and
    /// honoring post-update modal occlusion.
    pub fn restore_workspace_tab_session_from_dir(&mut self, dir: &Path, cx: &mut Context<Self>) -> bool {
        self.tab_session.suppress_persist = true;
        self.tab_session.debounce_generation = self.tab_session.debounce_generation.wrapping_add(1);
        self.tab_session.deferred_side_panels_by_chat.clear();
        self.tab_session.deferred_floating_by_chat.clear();
        self.tab_session.deferred_moments = None;
        self.tab_session.pending_restore_active_chat_id = None;

        let hydrated_chat_id = self.stage.read(cx).active_chat_id.or(self.bot_fusion.active_side_panel_chat_id);
        let Some(session) = load_workspace_tab_session(dir) else {
            if let Some(cid) = hydrated_chat_id {
                if self.bot_fusion.active_side_panel_chat_id.is_none() {
                    self.bot_fusion.active_side_panel_chat_id = Some(cid);
                }
            }
            self.tab_session.last_saved_fingerprint =
                serialize_workspace_tab_session_canonical(&self.capture_workspace_tab_session(cx)).ok();
            self.tab_session.last_observed_passive_sig = Some(self.compute_passive_tab_session_sig(cx));
            self.tab_session.suppress_persist = false;
            return false;
        };

        self.prebump_tab_sequences_for_session(&session);
        if let Some(ref bs) = session.browser_session {
            if !bs.tabs.is_empty() || !bs.closed_tabs.is_empty() {
                let bw = self.ensure_browser_workspace_background(cx);
                bw.update(cx, |w, wcx| w.restore_persisted_session_tabs(bs, wcx));
            }
        }
        self.session_sync.active_topic_by_chat.clear();
        for (&cid, &tid) in &session.active_topic_by_chat {
            self.session_sync.active_topic_by_chat.insert(cid, tid);
        }
        if let Some(panel) = session.active_panel.map(ActiveWorkspacePanel::from) {
            self.restore_active_workspace_panel(panel, cx);
        }
        if let Some(ref pm) = session.moments {
            if self.community_workspace.is_some() {
                self.apply_persisted_moments(pm, cx);
            } else {
                self.tab_session.deferred_moments = Some(pm.clone());
            }
        }

        self.tab_session.deferred_side_panels_by_chat = session.side_panels_by_chat;
        for fw in session.floating_windows {
            self.tab_session.deferred_floating_by_chat.entry(fw.bound_chat_id).or_default().push(fw);
        }
        if let Some(cid) = hydrated_chat_id {
            self.tab_session.pending_restore_active_chat_id = None;
            self.bot_fusion.active_side_panel_chat_id = Some(cid);
            let _ = self.hydrate_deferred_chat_workspace_if_needed(cid, cx);
        } else {
            self.tab_session.pending_restore_active_chat_id = session.active_chat_id;
            if let Some(ref unscoped) = session.unscoped_side_panel {
                self.bot_fusion.active_side_panel_chat_id = None;
                self.hydrate_right_side_panel(unscoped, None, cx);
            }
        }
        if let Some(ref pd) = session.floating_dock {
            let dock = &mut self.overlays.floating_dock;
            dock.mode = GlobalFloatingDockMode::EdgeButton;
            dock.kind = Some(pd.kind.into());
            dock.active_item_id = pd.active_item_id.clone();
            dock.active_track_id = pd.active_track_id.clone();
            dock.title = pd.title.clone();
            dock.subtitle = pd.subtitle.clone();
            dock.cover_emoji = pd.cover_emoji.clone();
            dock.cover_image_url = pd.cover_image_url.clone();
            dock.is_playing_or_active = false;
            dock.music_lyrics_open = false;
            dock.music_queue_open = false;
            dock.game_target = pd.game_target.as_ref().map(Into::into);
            dock.game_webview = None;
            dock.game_webview_loaded_id = None;
            dock.game_status_notice = None;
            self.sync_floating_dock_host_flags(cx);
        }

        self.sync_restored_native_webview_occlusion(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.tab_session.last_saved_fingerprint =
            serialize_workspace_tab_session_canonical(&self.capture_workspace_tab_session(cx)).ok();
        self.tab_session.last_observed_passive_sig = Some(self.compute_passive_tab_session_sig(cx));
        self.tab_session.suppress_persist = false;
        cx.notify();
        true
    }
}
