#![forbid(unsafe_code)]
//! Workspace tab-session state, zero-allocation passive mutation tracking,
//! canonical snapshot capture, sequence pre-bumping, cold-cache active-chat recovery,
//! guest cleanup, and debounced/eager atomic persistence for `AppShell`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use gpui::{App, AsyncApp, Context, WeakEntity};

use crate::views::app_shell::shell_bot_fusion::{
    OpenBotRightSidePanelState, ShellBotFusionState, WorkspaceCustomTab, WorkspaceCustomTabKind,
};
use crate::views::app_shell::shell_floating_tabs::{
    ChatFloatingWindow, FloatingTabContent, SidePanelMiniAppTab,
};
use crate::views::app_shell::shell_state::{
    FloatingGameTarget, GlobalFloatingDockMode, GlobalFloatingDockState,
};
use crate::views::app_shell::tab_session_store::{
    PersistedCustomTab, PersistedCustomTabKind, PersistedFloatingDock, PersistedFloatingGameTarget,
    PersistedFloatingMediaKind, PersistedFloatingTabContent, PersistedFloatingWindow,
    PersistedMiniAppTab, PersistedMiniAppTabKind, PersistedMomentsState, PersistedRightSidePanel,
    WORKSPACE_TAB_SESSION_SCHEMA_VERSION, WorkspaceTabSessionV1, is_safe_http_url, now_unix_ms,
    parse_numeric_tab_seq, save_workspace_tab_session, serialize_workspace_tab_session_canonical,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

const TAB_SESSION_DEBOUNCE_MS: u64 = 250;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PassiveTabSessionSignature {
    active_panel: ActiveWorkspacePanel,
    active_chat_id: Option<u64>,
    active_topic_by_chat: BTreeMap<u64, i64>,
    floating_dock: Option<PersistedFloatingDock>,
}

impl PassiveTabSessionSignature {
    /// Allocation-free hot-path comparison executed during `AppShell::render`.
    fn matches(
        &self,
        active_panel: ActiveWorkspacePanel,
        active_chat_id: Option<u64>,
        live_topics: &HashMap<u64, i64>,
        live_dock: &GlobalFloatingDockState,
    ) -> bool {
        self.active_panel == active_panel
            && self.active_chat_id == active_chat_id
            && topic_maps_equal(live_topics, &self.active_topic_by_chat)
            && floating_dock_matches(live_dock, self.floating_dock.as_ref())
    }
}

/// Shell-owned runtime state coordinating tab-session debouncing, save suppression across
/// startup/teardown boundaries, fingerprint dedup, cold-cache active-chat restoration, and
/// lazy per-chat restoration.
#[derive(Debug, Clone)]
pub(crate) struct ShellTabSessionState {
    pub(crate) suppress_persist: bool,
    pub(crate) debounce_generation: u64,
    pub(crate) last_saved_fingerprint: Option<Vec<u8>>,
    pub(crate) deferred_side_panels_by_chat: BTreeMap<u64, PersistedRightSidePanel>,
    pub(crate) deferred_floating_by_chat: BTreeMap<u64, Vec<PersistedFloatingWindow>>,
    pub(super) deferred_moments: Option<PersistedMomentsState>,
    pub(crate) pending_restore_active_chat_id: Option<u64>,
    pub(super) last_observed_passive_sig: Option<PassiveTabSessionSignature>,
}

impl Default for ShellTabSessionState {
    fn default() -> Self {
        Self {
            suppress_persist: true,
            debounce_generation: 0,
            last_saved_fingerprint: None,
            deferred_side_panels_by_chat: BTreeMap::new(),
            deferred_floating_by_chat: BTreeMap::new(),
            deferred_moments: None,
            pending_restore_active_chat_id: None,
            last_observed_passive_sig: None,
        }
    }
}

impl ShellTabSessionState {
    pub(crate) fn reset_for_account_boundary(&mut self) {
        self.suppress_persist = true;
        self.debounce_generation = self.debounce_generation.wrapping_add(1);
        self.last_saved_fingerprint = None;
        self.deferred_side_panels_by_chat.clear();
        self.deferred_floating_by_chat.clear();
        self.deferred_moments = None;
        self.pending_restore_active_chat_id = None;
        self.last_observed_passive_sig = None;
    }
}

fn topic_maps_equal(live: &HashMap<u64, i64>, cached: &BTreeMap<u64, i64>) -> bool {
    live.len() == cached.len() && cached.iter().all(|(k, v)| live.get(k) == Some(v))
}

fn floating_game_target_matches(
    live: Option<&FloatingGameTarget>,
    cached: Option<&PersistedFloatingGameTarget>,
) -> bool {
    use FloatingGameTarget as L;
    use PersistedFloatingGameTarget as P;
    match (live, cached) {
        (None, None) => true,
        (Some(L::InstalledFapp { app_id, version }), Some(P::InstalledFapp { app_id: pi, version: pv })) => {
            app_id == pi && version == pv
        }
        (Some(L::HostedUrl { app_id, launch_url }), Some(P::HostedUrl { app_id: pi, launch_url: pu })) => {
            app_id == pi && launch_url == pu
        }
        (
            Some(L::RemoteStoreApp { app_id, version, is_hosted_url, launch_url }),
            Some(P::RemoteStoreApp { app_id: pi, version: pv, is_hosted_url: ph, launch_url: pu }),
        ) => app_id == pi && version == pv && is_hosted_url == ph && launch_url == pu,
        (
            Some(L::OnlineMiniApp { bot_username, short_name, web_url }),
            Some(P::OnlineMiniApp { bot_username: pb, short_name: ps, web_url: pu }),
        ) => bot_username == pb && short_name == ps && web_url == pu,
        (Some(L::LegacyCreation { creation_id }), Some(P::LegacyCreation { creation_id: pc })) => {
            creation_id == pc
        }
        _ => false,
    }
}

fn floating_dock_matches(
    dock: &GlobalFloatingDockState,
    cached: Option<&PersistedFloatingDock>,
) -> bool {
    if dock.mode == GlobalFloatingDockMode::Hidden {
        return cached.is_none();
    }
    let Some(kind) = dock.kind else {
        return cached.is_none();
    };
    if dock.active_item_id.is_none() && dock.game_target.is_none() {
        return cached.is_none();
    }
    let Some(prev) = cached else {
        return false;
    };
    PersistedFloatingMediaKind::from(kind) == prev.kind
        && dock.active_item_id == prev.active_item_id
        && dock.active_track_id == prev.active_track_id
        && dock.title == prev.title
        && dock.subtitle == prev.subtitle
        && dock.cover_emoji == prev.cover_emoji
        && dock.cover_image_url == prev.cover_image_url
        && floating_game_target_matches(dock.game_target.as_ref(), prev.game_target.as_ref())
}

fn prebump_panel_tab_seqs(bot_fusion: &mut ShellBotFusionState, panel: &PersistedRightSidePanel) {
    for tab in &panel.miniapp_tabs {
        if let Some(seq) = parse_numeric_tab_seq(&tab.instance_id) {
            bot_fusion.global_miniapp_tab_seq = bot_fusion.global_miniapp_tab_seq.max(seq);
        }
    }
    for tab in &panel.custom_tabs {
        if let Some(seq) = parse_numeric_tab_seq(&tab.id) {
            bot_fusion.global_custom_tab_seq = bot_fusion.global_custom_tab_seq.max(seq);
        }
    }
}

fn capture_miniapp_tab(tab: &SidePanelMiniAppTab, cx: &App) -> Option<PersistedMiniAppTab> {
    let wv = tab.webview.read(cx);
    let app_title = if !tab.app_title.trim().is_empty() {
        tab.app_title.trim().to_string()
    } else {
        wv.persisted_display_title()
    };
    let kind = if wv.is_offline_fapp_mode() {
        let app_id = wv
            .persisted_app_id()
            .or_else(|| tab.app_id.clone())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        PersistedMiniAppTabKind::OfflineFapp { app_id }
    } else if wv.is_hosted_url_mode() {
        let app_id = wv.persisted_app_id().or_else(|| tab.app_id.clone()).unwrap_or_default();
        let live_url = wv.persisted_live_url();
        let url = if !live_url.is_empty() { live_url } else { tab.url.trim().to_string() };
        let short_name = if !tab.short_name.trim().is_empty() {
            tab.short_name.trim().to_string()
        } else {
            wv.current_short_name()
        };
        PersistedMiniAppTabKind::HostedUrl { app_id, url, short_name }
    } else {
        let bot_username = if !tab.bot_username.trim().is_empty() {
            tab.bot_username.trim().to_string()
        } else {
            wv.bot_username.trim().to_string()
        };
        let short_name = if !tab.short_name.trim().is_empty() {
            tab.short_name.trim().to_string()
        } else {
            wv.current_short_name()
        };
        let app_id = wv.persisted_app_id().or_else(|| tab.app_id.clone());
        let live_url = wv.persisted_live_url();
        let raw_url = if !live_url.is_empty() { live_url } else { tab.url.trim().to_string() };
        let custom_url = is_safe_http_url(&raw_url).then_some(raw_url);
        PersistedMiniAppTabKind::OnlineBotMiniApp {
            bot_username,
            short_name,
            app_id,
            custom_url,
            launch_mode: wv.persisted_launch_mode_str().map(str::to_string),
            start_param: wv.persisted_start_param(),
        }
    };
    Some(PersistedMiniAppTab {
        instance_id: tab.instance_id.clone(),
        kind,
        app_title,
        source_chat_id: tab.source_chat_id,
    })
}

fn capture_custom_tab(tab: &WorkspaceCustomTab) -> PersistedCustomTab {
    let kind = match tab.kind {
        WorkspaceCustomTabKind::Page => PersistedCustomTabKind::Page { body: tab.body.clone() },
        WorkspaceCustomTabKind::Terminal => PersistedCustomTabKind::Terminal {
            cwd: (!tab.terminal_cwd.trim().is_empty()).then(|| tab.terminal_cwd.clone()),
        },
        WorkspaceCustomTabKind::Presentation => PersistedCustomTabKind::Presentation {
            slides: tab.slides.clone(),
            active_slide_idx: tab.active_slide_idx,
        },
    };
    PersistedCustomTab { id: tab.id.clone(), title: tab.title.clone(), kind }
}

fn capture_right_side_panel(panel: &OpenBotRightSidePanelState, cx: &App) -> PersistedRightSidePanel {
    let is_default_readme_only = panel.state.files.tabs.len() == 1
        && panel.state.files.tabs[0].id == "file-readme"
        && panel.state.files.tabs[0].path == "workspace/README.md";
    let (files_open_paths, files_active_path) = if is_default_readme_only {
        (Vec::new(), None)
    } else {
        let open_paths = panel.state.files.tabs.iter().map(|t| t.path.clone()).collect();
        let active_path = panel
            .state
            .files
            .active_tab_id
            .as_deref()
            .and_then(|aid| panel.state.files.tabs.iter().find(|t| t.id == aid))
            .map(|t| t.path.clone());
        (open_paths, active_path)
    };
    PersistedRightSidePanel {
        open: panel.state.open,
        width_px: panel.state.width_px,
        lower_share: panel.state.lower_share as f32,
        maximized: panel.state.maximized,
        user_resized_width: panel.user_resized_width,
        pre_fullscreen_width_px: panel.pre_fullscreen_width_px,
        full_view_showing_bot: panel.full_view_showing_bot,
        full_view_bot_dock_mode: panel.full_view_bot_dock_mode.into(),
        open_tabs: panel.open_tabs.clone(),
        active_top_tab: panel.active_top_tab,
        split_bottom_pane: panel.split_bottom_pane,
        browser_tab_ids: panel.browser_tab_ids.clone(),
        active_browser_tab_id: panel.active_browser_tab_id.clone(),
        browser_page_tabs_shown: panel.browser_page_tabs_shown,
        miniapp_tabs: panel.miniapp_tabs.iter().filter_map(|t| capture_miniapp_tab(t, cx)).collect(),
        active_miniapp_tab_id: panel.active_miniapp_tab_id.clone(),
        custom_tabs: panel.custom_tabs.iter().map(capture_custom_tab).collect(),
        active_custom_tab_id: panel.active_custom_tab_id.clone(),
        files_open_paths,
        files_active_path,
    }
}

fn capture_floating_window(fw: &ChatFloatingWindow, cx: &App) -> Option<PersistedFloatingWindow> {
    let content = match &fw.content {
        FloatingTabContent::MiniApp(tab) => {
            PersistedFloatingTabContent::MiniApp(capture_miniapp_tab(tab, cx)?)
        }
        FloatingTabContent::BrowserTab { tab_id, title, url } => {
            PersistedFloatingTabContent::BrowserTab {
                tab_id: tab_id.clone(),
                title: title.clone(),
                url: url.clone(),
            }
        }
        FloatingTabContent::CustomTab(tab) => {
            PersistedFloatingTabContent::CustomTab(capture_custom_tab(tab))
        }
        FloatingTabContent::SidePane(pane) => PersistedFloatingTabContent::SidePane(*pane),
        FloatingTabContent::ComputerWindowStream(_) => return None,
    };
    Some(PersistedFloatingWindow {
        id: fw.id.clone(),
        bound_chat_id: fw.bound_chat_id,
        content,
        pos_x: fw.pos_x,
        pos_y: fw.pos_y,
        width: fw.width,
        height: fw.height,
        z_order: fw.z_order,
        collapsed: fw.collapsed,
    })
}

fn capture_persisted_floating_dock(dock: &GlobalFloatingDockState) -> Option<PersistedFloatingDock> {
    if dock.mode == GlobalFloatingDockMode::Hidden {
        return None;
    }
    let kind = dock.kind?;
    if dock.active_item_id.is_none() && dock.game_target.is_none() {
        return None;
    }
    Some(PersistedFloatingDock {
        kind: kind.into(),
        active_item_id: dock.active_item_id.clone(),
        active_track_id: dock.active_track_id.clone(),
        title: dock.title.clone(),
        subtitle: dock.subtitle.clone(),
        cover_emoji: dock.cover_emoji.clone(),
        cover_image_url: dock.cover_image_url.clone(),
        game_target: dock.game_target.as_ref().map(Into::into),
    })
}

fn panel_should_be_saved(panel: &PersistedRightSidePanel) -> bool {
    panel.has_any_workspace_tabs() || panel.open || panel.user_resized_width
}

impl AppShell {
    fn effective_persisted_active_chat_id(&self, cx: &App) -> Option<u64> {
        self.bot_fusion
            .active_side_panel_chat_id
            .or_else(|| self.stage.read(cx).active_chat_id)
            .or(self.tab_session.pending_restore_active_chat_id)
    }

    pub(super) fn compute_passive_tab_session_sig(&self, cx: &App) -> PassiveTabSessionSignature {
        let active_chat_id = self.effective_persisted_active_chat_id(cx);
        let active_topic_by_chat: BTreeMap<u64, i64> = self
            .session_sync
            .active_topic_by_chat
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect();
        PassiveTabSessionSignature {
            active_panel: self.active_panel,
            active_chat_id,
            active_topic_by_chat,
            floating_dock: capture_persisted_floating_dock(&self.overlays.floating_dock),
        }
    }

    /// Detects mutations made outside explicit tab hooks (`active_panel`, forum topics,
    /// global floating dock, or active chat selection) during render without heap allocations
    /// on the steady-state frame path.
    pub(crate) fn sync_passive_tab_session_mutations(&mut self, cx: &mut Context<Self>) {
        if self.tab_session.suppress_persist || !self.persist_account_stores {
            return;
        }
        let active_chat_id = self.effective_persisted_active_chat_id(cx);
        if let Some(prev) = self.tab_session.last_observed_passive_sig.as_ref() {
            if prev.matches(
                self.active_panel,
                active_chat_id,
                &self.session_sync.active_topic_by_chat,
                &self.overlays.floating_dock,
            ) {
                return;
            }
            self.tab_session.last_observed_passive_sig =
                Some(self.compute_passive_tab_session_sig(cx));
            self.schedule_workspace_tab_session_save(cx);
        } else {
            self.tab_session.last_observed_passive_sig =
                Some(self.compute_passive_tab_session_sig(cx));
        }
    }

    /// Captures a complete, versioned [`WorkspaceTabSessionV1`] snapshot across active, parked,
    /// and still-deferred per-chat workspaces without waking unvisited chats.
    pub fn capture_workspace_tab_session(&self, cx: &App) -> WorkspaceTabSessionV1 {
        let active_chat_id = self.effective_persisted_active_chat_id(cx);
        let active_topic_by_chat: BTreeMap<u64, i64> = self
            .session_sync
            .active_topic_by_chat
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect();
        let browser_session = self
            .browser_workspace
            .as_ref()
            .map(|bw| bw.read(cx).capture_persisted_session_tabs());
        let moments = self
            .community_workspace
            .as_ref()
            .map(|cw| {
                let m = &cw.read(cx).state.moments;
                PersistedMomentsState {
                    sub_view: (&m.sub_view).into(),
                    feed_tab: m.feed_tab.into(),
                    profile_tab: m.profile_tab.into(),
                    music_filter: m.music_filter.into(),
                    books_filter: m.books_filter.into(),
                    games_filter: m.games_filter.into(),
                    shop_filter: m.shop_filter.into(),
                }
            })
            .or_else(|| self.tab_session.deferred_moments.clone());

        let mut side_panels_by_chat = self.tab_session.deferred_side_panels_by_chat.clone();
        for (&cid, parked) in &self.bot_fusion.side_panel_by_chat {
            let snap = capture_right_side_panel(parked, cx);
            if panel_should_be_saved(&snap) {
                side_panels_by_chat.insert(cid, snap);
            } else {
                side_panels_by_chat.remove(&cid);
            }
        }
        let active_side_snap = capture_right_side_panel(&self.bot_fusion.side_panel, cx);
        let unscoped_side_panel = if let Some(cid) = self.bot_fusion.active_side_panel_chat_id {
            if panel_should_be_saved(&active_side_snap) {
                side_panels_by_chat.insert(cid, active_side_snap);
            } else {
                side_panels_by_chat.remove(&cid);
            }
            None
        } else {
            panel_should_be_saved(&active_side_snap).then_some(active_side_snap)
        };

        let mut floating_windows: Vec<PersistedFloatingWindow> = self
            .tab_session
            .deferred_floating_by_chat
            .values()
            .flatten()
            .cloned()
            .collect();
        for fw in &self.floating_tabs.windows {
            if let Some(captured) = capture_floating_window(fw, cx) {
                floating_windows.push(captured);
            }
        }

        let mut session = WorkspaceTabSessionV1 {
            version: WORKSPACE_TAB_SESSION_SCHEMA_VERSION,
            saved_at_unix_ms: now_unix_ms(),
            active_panel: Some(self.active_panel.into()),
            active_chat_id,
            active_topic_by_chat,
            browser_session,
            moments,
            unscoped_side_panel,
            side_panels_by_chat,
            floating_windows,
            floating_dock: capture_persisted_floating_dock(&self.overlays.floating_dock),
        };
        session.sanitize();
        session
    }

    /// Public flush wrapper for tests and explicit lifecycle checkpoints.
    pub fn flush_workspace_tab_session_now(&mut self, cx: &mut Context<Self>) {
        self.persist_workspace_tab_session_now(cx);
    }

    /// Returns the pending cold-cache `active_chat_id` awaiting authoritative dialog load, if any.
    pub fn pending_restore_active_chat_id(&self) -> Option<u64> {
        self.tab_session.pending_restore_active_chat_id
    }

    /// Returns chat IDs currently parked in deferred storage awaiting lazy hydration.
    pub fn deferred_workspace_chat_ids(&self) -> Vec<u64> {
        let mut ids: HashSet<u64> = self
            .tab_session
            .deferred_side_panels_by_chat
            .keys()
            .copied()
            .collect();
        ids.extend(self.tab_session.deferred_floating_by_chat.keys().copied());
        let mut out: Vec<u64> = ids.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Immediately persists the current workspace tab session atomically if dirty.
    pub(crate) fn persist_workspace_tab_session_now(&mut self, cx: &mut Context<Self>) {
        if self.tab_session.suppress_persist || !self.persist_account_stores {
            return;
        }
        self.tab_session.debounce_generation =
            self.tab_session.debounce_generation.wrapping_add(1);
        self.tab_session.last_observed_passive_sig = Some(self.compute_passive_tab_session_sig(cx));
        let snapshot = self.capture_workspace_tab_session(cx);
        let Ok(canonical) = serialize_workspace_tab_session_canonical(&snapshot) else {
            return;
        };
        if self.tab_session.last_saved_fingerprint.as_deref() == Some(canonical.as_slice()) {
            return;
        }
        match save_workspace_tab_session(&self.preferences_dir, &snapshot) {
            Ok(saved_canonical) => {
                self.tab_session.last_saved_fingerprint = Some(saved_canonical);
            }
            Err(err) => {
                eprintln!("[Fabushi][tab-session] failed persisting workspace tabs: {err}");
            }
        }
    }

    /// Coalesces frequent edits (resize drags, Page/Presentation typing) into a 250ms save.
    pub(crate) fn schedule_workspace_tab_session_save(&mut self, cx: &mut Context<Self>) {
        if self.tab_session.suppress_persist || !self.persist_account_stores {
            return;
        }
        self.tab_session.debounce_generation =
            self.tab_session.debounce_generation.wrapping_add(1);
        let target_gen = self.tab_session.debounce_generation;
        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(Duration::from_millis(TAB_SESSION_DEBOUNCE_MS))
                .await;
            let _ = weak_shell.update(app, |shell, cx| {
                if shell.tab_session.debounce_generation == target_gen {
                    shell.persist_workspace_tab_session_now(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn deferred_side_panel_tab_count_for_chat(&self, chat_id: u64) -> usize {
        self.tab_session
            .deferred_side_panels_by_chat
            .get(&chat_id)
            .map(PersistedRightSidePanel::total_tab_count)
            .unwrap_or(0)
    }

    pub(crate) fn deferred_floating_window_count_for_chat(&self, chat_id: u64) -> usize {
        self.tab_session
            .deferred_floating_by_chat
            .get(&chat_id)
            .map(Vec::len)
            .unwrap_or(0)
    }

    /// Returns whether browser `tab_id` is referenced by any unvisited deferred chat's
    /// docked side panel or floating windows so active chats cannot steal deferred tabs.
    pub(crate) fn is_browser_tab_owned_by_deferred_chat(&self, tab_id: &str) -> bool {
        self.tab_session
            .deferred_side_panels_by_chat
            .values()
            .any(|panel| panel.browser_tab_ids.iter().any(|id| id == tab_id))
            || self
                .tab_session
                .deferred_floating_by_chat
                .values()
                .flatten()
                .any(|fw| {
                    matches!(
                        &fw.content,
                        PersistedFloatingTabContent::BrowserTab { tab_id: id, .. } if id == tab_id
                    )
                })
    }

    /// Pre-bumps all global ID and z-order sequences across unscoped, per-chat, and floating
    /// workspaces BEFORE active-chat hydration so newly created tabs/windows in Chat A can
    /// never collide with unvisited deferred Chat B.
    pub(super) fn prebump_tab_sequences_for_session(&mut self, session: &WorkspaceTabSessionV1) {
        if let Some(ref unscoped) = session.unscoped_side_panel {
            prebump_panel_tab_seqs(&mut self.bot_fusion, unscoped);
        }
        for panel in session.side_panels_by_chat.values() {
            prebump_panel_tab_seqs(&mut self.bot_fusion, panel);
        }
        for win in &session.floating_windows {
            if let Some(seq) = parse_numeric_tab_seq(&win.id) {
                self.floating_tabs.next_seq = self.floating_tabs.next_seq.max(seq);
            }
            self.floating_tabs.next_z = self.floating_tabs.next_z.max(win.z_order);
            match &win.content {
                PersistedFloatingTabContent::MiniApp(tab) => {
                    if let Some(seq) = parse_numeric_tab_seq(&tab.instance_id) {
                        self.bot_fusion.global_miniapp_tab_seq =
                            self.bot_fusion.global_miniapp_tab_seq.max(seq);
                    }
                }
                PersistedFloatingTabContent::CustomTab(tab) => {
                    if let Some(seq) = parse_numeric_tab_seq(&tab.id) {
                        self.bot_fusion.global_custom_tab_seq =
                            self.bot_fusion.global_custom_tab_seq.max(seq);
                    }
                }
                PersistedFloatingTabContent::BrowserTab { .. }
                | PersistedFloatingTabContent::SidePane(_) => {}
            }
        }
        self.bot_fusion.side_panel.miniapp_tab_seq = self
            .bot_fusion
            .side_panel
            .miniapp_tab_seq
            .max(self.bot_fusion.global_miniapp_tab_seq);
        self.bot_fusion.side_panel.custom_tab_seq = self
            .bot_fusion
            .side_panel
            .custom_tab_seq
            .max(self.bot_fusion.global_custom_tab_seq);
    }

    pub(super) fn apply_persisted_moments(
        &mut self,
        persisted: &PersistedMomentsState,
        cx: &mut Context<Self>,
    ) {
        let Some(cw) = self.community_workspace.clone() else {
            return;
        };
        cw.update(cx, |w, wcx| {
            w.state.moments.sub_view = (&persisted.sub_view).into();
            w.state.moments.feed_tab = persisted.feed_tab.into();
            w.state.moments.profile_tab = persisted.profile_tab.into();
            w.state.moments.music_filter = persisted.music_filter.into();
            w.state.moments.books_filter = persisted.books_filter.into();
            w.state.moments.games_filter = persisted.games_filter.into();
            w.state.moments.shop_filter = persisted.shop_filter.into();
            wcx.notify();
        });
    }

    /// Consumes and applies deferred Moments sub-tabs/filters once `community_workspace` exists
    /// (including manual opens via `open_community_workspace` or docked `Feed` pane).
    pub(crate) fn apply_deferred_moments_if_present(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pm) = self.tab_session.deferred_moments.take() else {
            return false;
        };
        if self.community_workspace.is_some() {
            self.apply_persisted_moments(&pm, cx);
            true
        } else {
            self.tab_session.deferred_moments = Some(pm);
            false
        }
    }

    /// Resolves a cold-cache deferred `active_chat_id` once authoritative dialogs have loaded,
    /// selecting it via the standard chat-selection path (`sidebar`, `stage`, and lazy hydration).
    pub fn try_apply_pending_restore_active_chat(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sidebar.read(cx).active_chat_id.is_some() {
            self.tab_session.pending_restore_active_chat_id = None;
            return false;
        }
        let Some(target_cid) = self.tab_session.pending_restore_active_chat_id else {
            return false;
        };
        let exists = self.sidebar.read(cx).dialogs.iter().any(|d| d.id == target_cid);
        if !exists {
            return false;
        }
        self.tab_session.pending_restore_active_chat_id = None;
        self.sync_selected_chat_inspector_and_stage(target_cid, cx);
        self.sidebar.update(cx, |_, sb_cx| sb_cx.notify());
        true
    }

    /// Clears guest-mode in-memory tab surfaces (including Moments workspace state) before
    /// binding an authenticated account so zero guest tabs or Moments filters leak into it.
    pub(crate) fn clear_guest_tab_surfaces_before_account_login(&mut self, cx: &mut Context<Self>) {
        for ov in self.all_miniapp_entities() {
            ov.update(cx, |w, _| w.close());
        }
        self.miniapps.miniapp_overlay = None;
        self.floating_tabs.reset();
        self.bot_fusion.reset_for_account_boundary();
        if let Some(bw) = self.browser_workspace.take() {
            bw.update(cx, |w, wcx| {
                w.set_workspace_visible(false, wcx);
                w.set_occluded(true, wcx);
            });
        }
        self.community_workspace = None;
        self.community_pending_share = None;
        self.community_ime_preedit_input_gen = None;
        let _ = self.overlays.floating_dock.dismiss();
        self.session_sync.active_topic_by_chat.clear();
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sidebar.update(cx, |sb, _| {
            sb.pending_drop_tab_to_chat = None;
            sb.floating_window_counts_by_chat.clear();
            sb.side_panel_tab_counts_by_chat.clear();
        });
    }
}
