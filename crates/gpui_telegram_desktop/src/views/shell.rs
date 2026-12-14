//! AppShell: Root Desktop View Orchestration (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.1).
//!
//! Unauthenticated onboarding/login delegates to `AuthWizardView`; authenticated workspace mounts
//! Sidebar + Stage/Composer + Inspector, lazy `SettingsRouter`, and `shell_overlays_render` overlays.

pub use crate::views::app_shell::shell_state::{
    FloatingGameTarget, GlobalFloatingDockMode, GlobalFloatingDockState, GlobalFloatingMediaKind,
    PointAndChatCapturedRaw, PointAndChatShellState, ShellCodingHostState, ShellComputersState,
    ShellMiniAppState, ShellOverlayState, ShellRemoteHostRuntime, ShellRtcTalkState,
    ShellSessionSyncState, ShellThemeVisualState, reconcile_stage_message_list,
    should_switch_to_chats_on_sidebar_selection,
};
pub use crate::views::app_shell::shell_truth::*;
pub use crate::views::auth::{
    AuthWizardEvent, AuthWizardTab, AuthWizardView, LoginInputField, LoginWizardStep,
    PendingAuthVaultBootstrap,
};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::shared_remote_engine;
use gpui_telegram_client::storage::Localstorage;
use gpui_telegram_client::{
    AccountScopeKey, AuthResponse, ClientConfig, StoredSession, TelegramClient,
};
use gpui_telegram_core::types::ChatId;

use crate::app::session::send_as_peers::SendAsKey;
use crate::app::{
    DesktopUpdateState, TelegramApp,
    preferences::{AppPreferences, ThemeMode},
};
use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::theme::{
    IconName, OpenBotColorScheme, TdesktopThemeMode, TdesktopThemePalette, tg_icon, tg_icon_rgba,
};
use crate::views::app_shell::account_isolation::AccountStorageLayout;
use crate::views::app_shell::{
    FabushiLocalHarness, FloatingTabContent, ModalContainer, ShellBotBrowserState,
    ShellBotFusionState, ShellContentHubState, ShellFloatingTabsState, ShellPanelState,
    ShellThemeTargets, TabDragPayload, TabDragSource, build_account_record, compute_shell_palette,
    local_subscription_bridge::ShellMagpieLocalState, propagate_theme_and_locale,
    resolve_active_target_chat_id, shell_theme::tdesktop_mode_for_window_appearance,
    window_connecting_widget::ConnectionStatus as BannerConnectionStatus,
};
use crate::views::apple_sidebar::{
    AppleSidebarEvent, PINNABLE_SECTIONS, RailHelpAction, load_page_rail_pins,
};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::chat_sidebar::{
    DialogDeliveryStatus, DialogItemModel, PendingCreateGroupRequest,
};
use crate::views::composer::BotKeyboard;
use crate::views::composer::limit_tray::{
    LimitTrayEvent, SessionFreeLimitPanel, SessionGoLimitTray,
};
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::agent_studio::{
    GlobalSearchResultItem, GlobalSearchSectionKind, GlobalSearchTab,
};
use crate::views::openbot::channel_editor::{
    ChannelCreateDialogModal, ChannelCreateMemberCandidate, ChannelCreateSubmission,
};
use crate::views::openbot::command_palette::{
    CommandPaletteAction, MOD_HOLD_TAB_HINT_DELAY_MS, ModHoldTabHintState, PaletteScope,
    UnifiedCommandPalette, build_default_overlay_stack, render_tab_hints_overlay,
};
use crate::views::openbot::{
    CreditLedgerEntry, OpenBotWorkspaceEvent, OpenBotWorkspaceShell, UsageAndCreditsState,
    UsageAndCreditsUiAction, load_openbot_host_analytics_scoped,
};
use crate::views::settings::{
    SettingsRouter,
    sections::{BillingCenterTab, SettingsLocalPasscodeSections},
    settings_type::SettingsSectionType,
};
use crate::views::sidebar::global_search_modal::GlobalSearchModal;
use crate::views::sidebar::openbot_sidebar_chrome::render_openbot_sidebar_topbar;
use crate::views::stage::cards::models::MessageContent;
use crate::views::stage::stage_bars::{
    MUSE_STAGE_TOP_CHROME_BOT_TOP_OFFSET_PX, MUSE_STAGE_TOP_CHROME_PEER_TOP_OFFSET_PX,
    OpenBotHeaderProps, TopBarUiAction, TopChromeAvatarSnapshot,
    render_muse_top_chrome_floating_avatar, render_openbot_conversation_header,
    render_openbot_right_panel_top_slot,
};
use crate::views::theme::global_theme_registry;
use crate::views::{
    AppleAppSidebar, BrowserWorkspace, CallOverlay, CanonicalComposer, ChatSidebar,
    CommunityWorkspace, ContentHubSection, ContentHubWorkspace, ContextInspector,
    ConversationStage, DownloadsManagerView, GlobalAudioPlayerBar, GlobalTasksWorkspace,
    MainMenuDrawer, MediaViewer, NavRail, UsageDialogView,
};
use crate::views::scenes::ScenesWorkspace;
use crate::window::WindowSubsystemRuntime;
use opencode_core::{
    CompiledOverlayStack, DEFAULT_COALESCE_MS, DraftJournal, FlushReason, HostOs, Keymap,
    MemorySweepEffect, MemorySweepEvent, MemorySweepMachine, MemorySweepState,
};

/// Narrow-viewport (`< 768px`) reading anchor tuple preserved across layout collapse (`OC-F32`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShellReadingAnchor {
    pub session_id: String,
    pub anchor_key: String,
    pub scroll_y: f32,
}

/// Top-level workspace panel state when authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveWorkspacePanel {
    Chats,
    Calls,
    TaskCenter,
    McpTools,
    Browser,
    Community,
    Scenes,
    OrcaBots,
    OrcaIde,
    Settings,
    RemoteComputers,
    OpenBot,
    ContentHub(ContentHubSection),
}

/// Cycles the 4 built-in Telegram Desktop theme palettes (`Night -> Tinted -> Day -> Classic`).
pub fn next_tdesktop_theme_cycle(current: TdesktopThemeMode) -> TdesktopThemeMode {
    match current {
        TdesktopThemeMode::Night => TdesktopThemeMode::Tinted,
        TdesktopThemeMode::Tinted => TdesktopThemeMode::Day,
        TdesktopThemeMode::Day => TdesktopThemeMode::Classic,
        TdesktopThemeMode::Classic => TdesktopThemeMode::Night,
    }
}

/// Toggles the UI language code between `zh-CN` and `en-US`.
pub fn toggled_language_code(current: &str) -> &'static str {
    if current.starts_with("zh") {
        "en-US"
    } else {
        "zh-CN"
    }
}

/// Maps `Cmd+1..9` keystrokes to primary `NavDestination` tabs when authenticated.
pub fn nav_destination_for_shortcut_digit(key: &str) -> Option<NavDestination> {
    match key {
        "1" => Some(NavDestination::Chats),
        "2" => Some(NavDestination::Folders),
        "3" => Some(NavDestination::Calls),
        "4" => Some(NavDestination::TaskCenter),
        "5" => Some(NavDestination::McpTools),
        "6" => Some(NavDestination::TalkMode),
        "7" => Some(NavDestination::SavedMessages),
        "8" => Some(NavDestination::Settings),
        "9" => Some(NavDestination::Browser),
        _ => None,
    }
}

/// Snapshot of per-chat composer metadata taken when entering `+` / modal isolation so canceling
/// back to the same chat restores reply/edit/attachments/bot-keyboard cleanly.
#[derive(Debug, Clone, Default)]
pub(crate) struct ComposeIsolationSnapshot {
    pub chat_id: Option<u64>,
    pub replying_to: Option<(u64, String, String)>,
    pub editing_message: Option<(u64, String)>,
    pub attachments: Vec<PathBuf>,
    pub bot_keyboard: Option<BotKeyboard>,
    pub is_bot_keyboard_open: bool,
}

/// Dedicated lightweight GPUI view hosting the centered top-chrome floating 80px bot/peer avatar
/// (`render_muse_top_chrome_floating_avatar`).
///
/// Isolating this view from `AppShell` ensures `window.current_view()` inside `live_avatar.rs`
/// resolves to `TopChromeAvatarHost` rather than `AppShell`, keeping 24fps pointer-gaze/hover and
/// working-mood ticks from invalidating `AppShell` or waking shell observers.
pub struct TopChromeAvatarHost {
    pub(crate) snapshot: Option<TopChromeAvatarSnapshot>,
    trigger_bounds_probe: Option<std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
}

impl TopChromeAvatarHost {
    pub fn new() -> Self {
        Self {
            snapshot: None,
            trigger_bounds_probe: None,
        }
    }

    pub fn has_snapshot(&self) -> bool {
        self.snapshot.is_some()
    }

    pub fn matches_probe(
        &self,
        probe: &std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    ) -> bool {
        self.trigger_bounds_probe
            .as_ref()
            .is_some_and(|existing| std::rc::Rc::ptr_eq(existing, probe))
    }

    /// Updates cached snapshot/probe during `AppShell::render()` without scheduling a redundant
    /// follow-up frame (returns `true` if state changed).
    pub fn sync_snapshot_for_render(
        &mut self,
        snapshot: Option<TopChromeAvatarSnapshot>,
        probe: Option<std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
    ) -> bool {
        let probe_same = match (&self.trigger_bounds_probe, &probe) {
            (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if self.snapshot == snapshot && probe_same {
            return false;
        }
        self.snapshot = snapshot;
        self.trigger_bounds_probe = probe;
        true
    }
}

impl EventEmitter<TopBarUiAction> for TopChromeAvatarHost {}

impl Render for TopChromeAvatarHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ref snap) = self.snapshot else {
            return div().into_any_element();
        };
        let props = snap.as_header_props(self.trigger_bounds_probe.clone());
        render_muse_top_chrome_floating_avatar(
            &props,
            snap.chat_left_px,
            snap.chat_width_px,
            &snap.palette,
            &snap.lang_id,
            cx,
            |_this, action, cx| {
                cx.emit(action);
            },
        )
        .unwrap_or_else(|| div().into_any_element())
    }
}

/// Root GPUI desktop view orchestrating workspace views, session lifecycle, routing, and overlays.
pub struct AppShell {
    pub nav_rail: Entity<NavRail>,
    pub apple_sidebar: Entity<AppleAppSidebar>,
    pub content_hub: Entity<ContentHubWorkspace>,
    pub sidebar: Entity<ChatSidebar>,
    pub stage: Entity<ConversationStage>,
    /// Isolated top-chrome floating avatar view so 24fps avatar hover/mood frames target ONLY
    /// `TopChromeAvatarHost` instead of `AppShell`.
    pub top_chrome_avatar: Entity<TopChromeAvatarHost>,
    pub composer: Entity<CanonicalComposer>,
    pub inspector: Entity<ContextInspector>,
    pub modal_container: Entity<ModalContainer>,
    pub main_menu_drawer: Entity<MainMenuDrawer>,
    pub tasks_workspace: Entity<GlobalTasksWorkspace>,
    pub audio_player_bar: Entity<GlobalAudioPlayerBar>,
    pub downloads_manager: Entity<DownloadsManagerView>,
    pub browser_workspace: Option<Entity<BrowserWorkspace>>,
    pub openbot_workspace: Option<Entity<OpenBotWorkspaceShell>>,
    pub community_workspace: Option<Entity<CommunityWorkspace>>,
    pub scenes_workspace: Option<Entity<ScenesWorkspace>>,
    /// Unified single local Fabushi Agent Harness anchor coordinating brand paths (`~/.fabushi/`),
    /// durable WAL state (`FabushiStateDb`), approval ledger, and per-account runtime roots.
    pub fabushi_harness: Option<Arc<FabushiLocalHarness>>,
    pub community_ime_preedit_input_gen: Option<u64>,
    pub community_pending_share: Option<(String, String)>,
    pub auth_wizard: Entity<AuthWizardView>,
    pub settings_router: Entity<SettingsRouter>,
    pub client: Arc<TelegramClient>,
    pub app_root_dir: PathBuf,
    pub active_account_scope: Option<AccountScopeKey>,
    pub(crate) persist_account_stores: bool,
    pub preferences_dir: PathBuf,
    pub preferences: AppPreferences,
    pub local_storage: Localstorage,
    pub app: TelegramApp,
    pub window_runtime: WindowSubsystemRuntime,
    pub panel_state: ShellPanelState,
    pub content_hub_state: ShellContentHubState,
    pub is_authenticated: bool,
    pub active_panel: ActiveWorkspacePanel,
    pub last_handled_nav_dest: Option<NavDestination>,
    pub last_handled_nav_trigger: u64,
    pub focus_handle: FocusHandle,
    pub ime: TextInputController,
    pub session_sync: ShellSessionSyncState,
    pub miniapps: ShellMiniAppState,
    pub rtc_talk: ShellRtcTalkState,
    pub e2ee_state: crate::views::app_shell::ShellE2eeState,
    pub overlays: ShellOverlayState,
    pub computers: ShellComputersState,
    pub remote_host: ShellRemoteHostRuntime,
    pub coding_host: ShellCodingHostState,
    pub magpie_local: ShellMagpieLocalState,
    pub bot_browser: ShellBotBrowserState,
    pub bot_fusion: ShellBotFusionState,
    pub floating_tabs: ShellFloatingTabsState,
    pub cua_runtime: crate::views::app_shell::ShellCuaRuntimeState,
    pub point_and_chat: PointAndChatShellState,
    /// Cross-platform OS keep-awake and App Nap suppression controller synchronized with
    /// `AppPreferences::keep_awake_when_locked`.
    pub keep_awake: crate::platform::keep_awake::KeepAwakeController,
    pub(crate) tab_session: crate::views::app_shell::ShellTabSessionState,
    pub theme_state: ShellThemeVisualState,
    pub last_window_appearance: Option<WindowAppearance>,
    pub(crate) window_activation_observed: bool,
    pub(crate) last_native_webview_owned_keyboard: bool,
    pub(crate) last_focus_restore_window_active: bool,
    pub scheduled_toast_id: Option<u64>,
    pub last_observed_toast_chat_id: Option<u64>,
    pub proxy_op_generation: u64,
    pub(crate) compose_isolation_snapshot: Option<ComposeIsolationSnapshot>,
    pub(crate) prev_composer_focused: std::cell::Cell<bool>,
    pub(crate) last_ime_modal_snapshot: Option<(
        crate::views::boxes::modal_types::ActiveTextField,
        Option<ModalDialogKind>,
    )>,
    /// Floating `Cmd/Ctrl+K` OpenBot `GlobalSearch` modal (`UI-F07`).
    pub global_search_modal: Option<Entity<GlobalSearchModal>>,
    /// Floating `440px` OpenBot `ChannelCreateDialog` modal (`UI-F11`).
    pub channel_create_dialog: Option<Entity<ChannelCreateDialogModal>>,
    /// Unified Fabushi `⌘K` / `⌘P` Command Palette entity (`OC-F34`).
    pub command_palette: Option<Entity<UnifiedCommandPalette>>,
    /// Mounted live Fabushi Usage & Quotas Dialog overlay (`OC-F30`).
    pub usage_dialog: Option<Entity<UsageDialogView>>,
    /// Mounted non-blocking inline composer tray for `429 provider.go-limit` (`OC-F30`).
    pub session_go_limit_tray: Entity<SessionGoLimitTray>,
    /// Mounted composer gate for `429 provider.free-limit` backed by `FreeLimitMachine` (`OC-F30`).
    pub session_free_limit_panel: Entity<SessionFreeLimitPanel>,
    /// Deterministic overlay stacking & Escape-priority kernel (`OC-F04`/`OC-F34`).
    pub overlay_stack: CompiledOverlayStack,
    /// Per-OS single-table keymap (`OC-F04`/`OC-F34`).
    pub keymap: Keymap,
    /// Quiet 30s active / zero-rested-wake memory reclamation state machine (`OC-F35`).
    pub memory_sweep: MemorySweepMachine,
    /// 400ms `Mod`-hold `1..=9` workspace tab hint overlay state (`OC-F34`).
    pub tab_hint_state: ModHoldTabHintState,
    /// Per-project `⇧⌘A` routine permission Auto-Accept state (`OC-F34`).
    pub auto_accept_enabled: bool,
    /// Active primary agent mode (`Build` / `Plan` / `Explore`) cycled via `Tab`/`Shift+Tab`.
    pub active_agent_mode: &'static str,
    /// Crash-safe write-behind composer draft journal flushed on hide/close (`OC-F07`/`OC-F33`).
    pub draft_journal: DraftJournal,
    /// Preserved `(session_id, anchor_key, scroll_y)` tuple across narrow `< 768px` resizes (`OC-F32`).
    pub last_reading_anchor: Option<ShellReadingAnchor>,
    /// Active lazy multi-theme preset identifier (`OC-F35`).
    pub active_theme_preset_id: String,
    pub(crate) chat_nav_history: crate::views::app_shell::openbot_shell_layout::ChatNavHistory,
    pub(crate) chat_nav_suppress_push: bool,
    pub(crate) last_nav_observed_selection_rev: u64,
}

impl AppShell {
    /// Creates an `AppShell` using the resolved default `ClientConfig`.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::new_with_client(Arc::new(TelegramClient::new(ClientConfig::resolve())), cx)
    }

    /// Creates a desktop `AppShell` anchored at `app_root_dir` with full per-account on-disk
    /// isolation (`<app_root_dir>/global/` and `<app_root_dir>/accounts/<scope.slug>/`).
    pub fn new_with_app_dir(
        app_root_dir: PathBuf,
        client: Arc<TelegramClient>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_shell(app_root_dir, true, client, cx)
    }

    /// Creates an `AppShell` bound to `client`, loads persisted preferences, wires observers,
    /// and attempts startup session hydration if a stored session is present.
    pub fn new_with_client(client: Arc<TelegramClient>, cx: &mut Context<Self>) -> Self {
        let persist_account_stores = client.local_store.cache_dir().is_some();
        let app_root_dir = if let Some(cache_dir) = client.local_store.cache_dir() {
            AccountStorageLayout::normalize_app_root_dir(&cache_dir)
        } else {
            AccountStorageLayout::normalize_app_root_dir(&ClientConfig::get_app_dir())
        };
        Self::build_shell(app_root_dir, persist_account_stores, client, cx)
    }

    fn build_shell(
        app_root_dir: PathBuf,
        persist_account_stores: bool,
        client: Arc<TelegramClient>,
        cx: &mut Context<Self>,
    ) -> Self {
        client
            .ws_transport
            .set_max_reconnect_attempts(client.config.max_reconnect_attempts);
        let srv = client.config.server_url.clone();

        let nav_rail = cx.new(|_| NavRail::new());
        let sidebar = cx.new(|_| {
            let mut sb = ChatSidebar::new();
            sb.configure_for_cloud_workspace(&srv);
            sb
        });
        let stage = cx.new(|_| {
            let mut st = ConversationStage::new();
            st.configure_for_cloud_workspace(&srv, None);
            st
        });
        let composer = cx.new(|_| CanonicalComposer::new());
        let inspector = cx.new(|_| {
            let mut insp = ContextInspector::new();
            insp.configure_for_cloud_workspace(&srv);
            insp
        });
        let modal_container = cx.new(|_| ModalContainer::new());
        let focus_handle = cx.focus_handle();

        let layout = AccountStorageLayout::new(app_root_dir);
        let app_root_dir = layout.app_root_dir().to_path_buf();
        let init_prefs_dir = if persist_account_stores {
            layout.ensure_global_dir()
        } else {
            app_root_dir.clone()
        };
        let mut local_storage = Localstorage::new(&init_prefs_dir);
        let _ = local_storage.start();
        let preferences = AppPreferences::load(&init_prefs_dir, &local_storage);
        let is_chinese_locale = preferences.localization.language_code.starts_with("zh");
        let init_radius = preferences.appearance.bubble_radius;
        let (theme_mode, raw_init_palette) =
            compute_shell_palette(&preferences, None, None, init_radius, None);
        let wiring = crate::views::app_shell::openbot_shell_layout::default_openbot_shell_wiring();
        let init_palette = if wiring.openbot_chrome_enabled {
            raw_init_palette.with_openbot_chrome()
        } else {
            raw_init_palette
        };
        let init_lang = if is_chinese_locale { "zh-CN" } else { "en" };

        composer.update(cx, |comp, _| {
            comp.send_on_enter = preferences.appearance.send_on_enter;
            comp.suggest_stickers_by_emoji = preferences.appearance.suggest_stickers_by_emoji;
            comp.loop_animated_stickers = preferences.appearance.loop_animated_stickers;
            comp.stickers_list.loop_animated = preferences.appearance.loop_animated_stickers;
        });
        stage.update(cx, |st, _| {
            st.loop_animated_stickers = preferences.appearance.loop_animated_stickers;
        });
        sidebar.update(cx, |sb, sb_cx| {
            sb.attach_nav_rail(nav_rail.clone(), sb_cx);
            crate::views::app_shell::openbot_shell_layout::configure_openbot_sidebar_for_shell(
                sb, wiring,
            );
            sb.set_collapsed(preferences.appearance.sidebar_collapsed);
            let _ = sb.load_openbot_width_prefs(&init_prefs_dir);
            sb.folder_tags_enabled = preferences.folder_tags_enabled;
            sb.set_notification_badge_rules(
                preferences.notifications.badge_count_messages,
                preferences.notifications.include_muted_in_badge,
            );
        });

        let init_pins = load_page_rail_pins(&init_prefs_dir);
        let apple_sidebar =
            cx.new(|_| AppleAppSidebar::new_with_pins(init_palette, init_lang, init_pins));
        let content_hub = cx.new(|_| ContentHubWorkspace::new(init_palette, init_lang));
        let main_menu_drawer = cx.new(|_| {
            let mut m = MainMenuDrawer::new(Vec::new(), 0);
            m.set_palette(init_palette);
            m.set_language(init_lang);
            m
        });
        let tasks_workspace = cx.new(|_| GlobalTasksWorkspace::new_live(init_palette, init_lang));
        let audio_player_bar = cx.new(|_| {
            let mut bar = GlobalAudioPlayerBar::new();
            bar.set_palette(init_palette);
            bar.set_language(init_lang);
            bar
        });
        let dl_history_path = init_prefs_dir.join("downloads_history_v1.json");
        let downloads_manager = cx.new(|_| {
            let mut dm = DownloadsManagerView::new();
            dm.set_palette(init_palette);
            dm.set_language(init_lang);
            dm.load_history(dl_history_path);
            dm
        });
        let auth_wizard = cx.new(|cx| {
            AuthWizardView::new(client.clone(), init_palette, is_chinese_locale, cx)
                .with_app_root_dir(&init_prefs_dir)
        });
        let settings_router =
            cx.new(|_| SettingsRouter::new(init_palette, is_chinese_locale, preferences.clone()));

        let mut init_theme_state =
            ShellThemeVisualState::new(init_palette, theme_mode, is_chinese_locale);
        init_theme_state.bubble_radius_px = init_radius;

        let mut overlays = ShellOverlayState::new();
        overlays.whats_new =
            crate::views::app_shell::shell_whats_new::ShellWhatsNewState::new_for_startup(
                &init_prefs_dir,
                crate::app::updater::CURRENT_APP_VERSION,
            );

        let init_fabushi_harness = if persist_account_stores {
            FabushiLocalHarness::open_for_shell(&app_root_dir, &init_prefs_dir, None)
                .ok()
                .map(Arc::new)
        } else {
            None
        };

        let draft_journal_path = init_prefs_dir.join("composer_drafts.ndjson");
        let top_chrome_avatar = cx.new(|_| TopChromeAvatarHost::new());
        let session_go_limit_tray = cx.new(|_| SessionGoLimitTray::new(init_palette, init_lang));
        let session_free_limit_panel =
            cx.new(|_| SessionFreeLimitPanel::new(init_palette, init_lang));
        let init_point_hotkey_label =
            fabushi_ui_specs::point_and_chat::HotkeySpec::parse(&preferences.point_and_chat_hotkey)
                .unwrap_or_else(|_| {
                    fabushi_ui_specs::point_and_chat::HotkeySpec::default_for_platform(
                        std::env::consts::OS,
                    )
                })
                .display_label(cfg!(target_os = "macos"));
        let mut shell_instance = Self {
            nav_rail,
            apple_sidebar,
            content_hub,
            sidebar,
            stage,
            top_chrome_avatar,
            composer,
            inspector,
            modal_container,
            main_menu_drawer,
            tasks_workspace,
            audio_player_bar,
            downloads_manager,
            browser_workspace: None,
            openbot_workspace: None,
            community_workspace: None,
            scenes_workspace: None,
            fabushi_harness: init_fabushi_harness,
            community_ime_preedit_input_gen: None,
            community_pending_share: None,
            auth_wizard,
            settings_router,
            client: client.clone(),
            app_root_dir,
            active_account_scope: None,
            persist_account_stores,
            preferences_dir: init_prefs_dir,
            preferences,
            local_storage,
            app: TelegramApp::new(),
            window_runtime: WindowSubsystemRuntime::new(),
            panel_state: ShellPanelState::default(),
            content_hub_state: ShellContentHubState::new(),
            is_authenticated: false,
            active_panel: ActiveWorkspacePanel::Chats,
            last_handled_nav_dest: Some(NavDestination::Chats),
            last_handled_nav_trigger: 0,
            focus_handle,
            ime: TextInputController::new(),
            session_sync: ShellSessionSyncState::new(),
            miniapps: ShellMiniAppState::new(),
            rtc_talk: ShellRtcTalkState::new(),
            e2ee_state: crate::views::app_shell::ShellE2eeState::new(),
            overlays,
            computers: ShellComputersState::new(),
            remote_host: ShellRemoteHostRuntime::new(),
            coding_host: ShellCodingHostState::new(),
            magpie_local: ShellMagpieLocalState::new(),
            bot_browser: ShellBotBrowserState::new(),
            bot_fusion: ShellBotFusionState::default(),
            floating_tabs: ShellFloatingTabsState::new(),
            cua_runtime: crate::views::app_shell::ShellCuaRuntimeState::new(),
            point_and_chat: PointAndChatShellState::new(
                init_lang.starts_with("zh"),
                init_palette,
                init_point_hotkey_label,
            ),
            keep_awake: crate::platform::keep_awake::KeepAwakeController::new(),
            tab_session: crate::views::app_shell::ShellTabSessionState::default(),
            theme_state: init_theme_state,
            last_window_appearance: None,
            window_activation_observed: false,
            last_native_webview_owned_keyboard: false,
            last_focus_restore_window_active: false,
            scheduled_toast_id: None,
            last_observed_toast_chat_id: None,
            proxy_op_generation: 0,
            compose_isolation_snapshot: None,
            prev_composer_focused: std::cell::Cell::new(false),
            last_ime_modal_snapshot: None,
            global_search_modal: None,
            channel_create_dialog: None,
            command_palette: None,
            usage_dialog: None,
            session_go_limit_tray,
            session_free_limit_panel,
            overlay_stack: build_default_overlay_stack(),
            keymap: Keymap::for_os(HostOs::current()),
            memory_sweep: MemorySweepMachine::new(),
            tab_hint_state: ModHoldTabHintState::new(),
            auto_accept_enabled: false,
            active_agent_mode: "Build",
            draft_journal: DraftJournal::new(draft_journal_path, DEFAULT_COALESCE_MS),
            last_reading_anchor: None,
            active_theme_preset_id: if theme_mode.is_dark() {
                "dark".to_string()
            } else {
                "light".to_string()
            },
            chat_nav_history: crate::views::app_shell::openbot_shell_layout::ChatNavHistory::new(),
            chat_nav_suppress_push: false,
            last_nav_observed_selection_rev: 0,
        };

        shell_instance.overlays.is_passcode_locked = shell_instance.has_local_passcode_configured();
        shell_instance.wire_workspace_observers(cx);
        cx.subscribe(
            &shell_instance.top_chrome_avatar,
            |shell, _, action: &TopBarUiAction, cx| {
                shell.stage.update(cx, |st, scx| {
                    st.handle_topbar_action(action.clone(), scx);
                });
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &shell_instance.session_go_limit_tray,
            |shell, _, ev: &LimitTrayEvent, cx| {
                shell.handle_limit_tray_event(ev.clone(), cx);
            },
        )
        .detach();
        cx.subscribe(
            &shell_instance.session_free_limit_panel,
            |shell, _, ev: &LimitTrayEvent, cx| {
                shell.handle_limit_tray_event(ev.clone(), cx);
            },
        )
        .detach();
        cx.observe(&shell_instance.tasks_workspace, |shell, _, cx| {
            shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
        })
        .detach();
        cx.observe(&shell_instance.sidebar, |shell, _, cx| {
            shell.process_openbot_sidebar_hooks(cx);
        })
        .detach();
        cx.observe(&shell_instance.audio_player_bar, |shell, bar, cx| {
            if let Some(act) = bar.update(cx, |b, _| b.take_action()) {
                shell.handle_audio_player_bar_action(act, cx);
            }
        })
        .detach();
        cx.observe(&shell_instance.downloads_manager, |shell, dm, cx| {
            if let Some(act) = dm.update(cx, |d, _| d.take_action()) {
                shell.handle_downloads_manager_action(act, cx);
            }
        })
        .detach();
        shell_instance.sync_theme_and_locale_to_views(cx);
        shell_instance.hydrate_settings_from_preferences(cx);
        shell_instance.sync_keep_awake_from_preferences(cx);
        shell_instance.ensure_openbot_chrome_palette(cx);
        shell_instance.refresh_settings_truth(cx);
        shell_instance.init_point_and_chat(cx);
        shell_instance.ensure_remote_host_runtime_bootstrapped(cx);
        let _ = shell_instance.ensure_flagship_fapp_ready(cx);

        let weak_for_sidebar = cx.entity().downgrade();
        shell_instance.sidebar.update(cx, |sb, scx| {
            sb.set_on_login_requested(move |_window, app| {
                let _ = weak_for_sidebar.update(app, |shell, scx| {
                    shell.open_login_modal(None, None, scx);
                });
            });
            scx.notify();
        });
        let weak_for_stage = cx.entity().downgrade();
        shell_instance.stage.update(cx, |st, stcx| {
            st.set_on_login_requested(move |_window, app| {
                let _ = weak_for_stage.update(app, |shell, scx| {
                    shell.open_login_modal(None, None, scx);
                });
            });
            stcx.notify();
        });
        shell_instance.sync_auth_chrome_state(cx);

        if let Some(stored) = shell_instance.load_stored_session_for_shell() {
            let provisional_auth = AuthResponse {
                token: stored.token.clone(),
                session_id: stored.session_id.clone(),
                user_id: stored.user_id,
                username: stored.username.clone(),
                first_name: None,
                created_at: None,
                expires_at: None,
            };
            shell_instance.apply_authenticated_session(provisional_auth, cx);

            let verify_client = shell_instance.client.clone();
            let verify_auth_gen = shell_instance.session_sync.account_generation();
            let verify_token = stored.token.clone();
            let verify_user_id = stored.user_id;
            let verify_session_id = stored.session_id.clone();
            let verify_username = stored.username.clone();

            cx.spawn(
                async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                    let verify_res = verify_client.http_client.get_me(&verify_token).await;
                    let _ = weak_shell.update(app, |shell, cx| {
                        if !shell.is_authenticated
                            || shell.session_sync.account_generation() != verify_auth_gen
                            || shell.session_sync.session_token.as_deref()
                                != Some(verify_token.as_str())
                            || shell.session_sync.user_id != Some(verify_user_id)
                            || !Arc::ptr_eq(&shell.client, &verify_client)
                        {
                            return;
                        }
                        match verify_res {
                            Ok(me) => {
                                let resolved_username = me
                                    .username
                                    .clone()
                                    .filter(|u| !u.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        shell
                                            .session_sync
                                            .username
                                            .clone()
                                            .unwrap_or_else(|| verify_username.clone())
                                    });
                                if me.user_id > 0 && me.user_id != verify_user_id {
                                    let auth = AuthResponse {
                                        token: verify_token,
                                        session_id: verify_session_id,
                                        user_id: me.user_id,
                                        username: resolved_username,
                                        first_name: me.first_name,
                                        created_at: me.created_at,
                                        expires_at: me.expires_at,
                                    };
                                    shell.apply_authenticated_session(auth, cx);
                                    return;
                                }
                                if let Some(ref fname) = me.first_name {
                                    if !fname.trim().is_empty() {
                                        shell.client.local_store.set_cached_user_display_name(
                                            Some(fname.trim().to_string()),
                                        );
                                    }
                                }
                                shell.client.update_auth_profile(
                                    verify_user_id,
                                    resolved_username.clone(),
                                    me.first_name.clone(),
                                    me.created_at,
                                    me.expires_at,
                                );
                                shell.session_sync.username = Some(resolved_username.clone());
                                let full_name = me
                                    .first_name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(resolved_username.as_str())
                                    .to_string();
                                let acc = build_account_record(
                                    verify_user_id,
                                    &full_name,
                                    &resolved_username,
                                    "",
                                    "",
                                );
                                shell.app.bind_authenticated_session(
                                    verify_user_id,
                                    &full_name,
                                    "",
                                );
                                shell.window_runtime.bind_session_user(
                                    verify_user_id,
                                    &full_name,
                                    "",
                                );
                                shell.nav_rail.update(cx, |r, _| {
                                    r.set_account(&acc.avatar_initials, &acc.display_name);
                                });
                                shell.save_stored_session_for_shell(
                                    &StoredSession {
                                        server_url: shell.client.config.server_url.clone(),
                                        user_id: verify_user_id,
                                        username: resolved_username.clone(),
                                        token: verify_token.clone(),
                                        session_id: verify_session_id.clone(),
                                        created_at_ms: stored.created_at_ms,
                                    },
                                    Some(&full_name),
                                );
                                shell.refresh_main_menu_accounts(
                                    verify_user_id,
                                    &full_name,
                                    &resolved_username,
                                    cx,
                                );
                                cx.notify();
                            }
                            Err(
                                gpui_telegram_client::HttpClientError::Unauthorized(_)
                                | gpui_telegram_client::HttpClientError::Api {
                                    status: 401 | 403,
                                    ..
                                },
                            ) => {
                                shell.logout(cx);
                                shell.enqueue_localized_non_chat_toast(
                                    "登录状态已过期，可随时重新登录",
                                    "Saved session expired — you can sign in again anytime",
                                    3600,
                                    cx,
                                );
                                cx.notify();
                            }
                            Err(_) => {
                                // Transient network/timeout/5xx: preserve cached workspace offline
                                // just like Telegram Desktop instead of wiping the user's session.
                                shell.window_runtime.set_connection_status(
                                    BannerConnectionStatus::WaitingForNetwork,
                                    None,
                                );
                                cx.notify();
                            }
                        }
                    });
                },
            )
            .detach();
        } else if shell_instance.persist_account_stores {
            let prefs_dir = shell_instance.preferences_dir.clone();
            shell_instance.restore_workspace_tab_session_from_dir(&prefs_dir, cx);
        } else {
            shell_instance.tab_session.suppress_persist = false;
        }

        shell_instance
    }

    pub fn storage_layout(&self) -> AccountStorageLayout {
        AccountStorageLayout::new(&self.app_root_dir)
    }

    /// Lazily initializes (or re-binds on account switch) the single desktop [`FabushiLocalHarness`].
    ///
    /// Always anchors persistent state to the active account's `preferences_dir` when
    /// `persist_account_stores` is enabled, and safely falls back to a process-isolated ephemeral
    /// state DB in non-persistent/headless test environments without touching user home directories.
    pub fn ensure_fabushi_harness(&mut self) -> Arc<FabushiLocalHarness> {
        let scope_slug = self.active_account_scope_slug();
        let feed_user_id = self.session_sync.user_id.map(|uid| uid.to_string());
        let feed_lang = self.active_lang_id().to_string();
        let feed_author = self.resolve_primary_feed_author_identity();
        if let Some(ref existing) = self.fabushi_harness {
            if existing.matches_scope(&self.preferences_dir, scope_slug.as_deref()) {
                if let Some(ref driver) = self.bot_browser.desktop_feed_driver {
                    driver.set_user_id(feed_user_id);
                    driver.set_language_id(feed_lang);
                    driver.set_author_identity(feed_author);
                    existing.bind_desktop_feed_driver(driver);
                    if !existing.feed_service().has_driver() {
                        existing.feed_service().set_driver(Arc::clone(driver)
                            as Arc<dyn fabushi_harness::feed::FeedGenerationDriver>);
                    }
                } else {
                    let driver = Arc::new(
                        crate::views::app_shell::desktop_feed_driver::DesktopCompositeFeedDriver::new(
                            Arc::clone(&self.bot_browser.shared_local_fabushi),
                            Arc::clone(&self.client),
                            feed_user_id,
                            feed_lang,
                        ),
                    );
                    driver.set_author_identity(feed_author);
                    existing.bind_desktop_feed_driver(&driver);
                    existing.feed_service().set_driver(Arc::clone(&driver)
                        as Arc<dyn fabushi_harness::feed::FeedGenerationDriver>);
                    self.bot_browser.desktop_feed_driver = Some(driver);
                }
                existing.start_autonomous_feed_scheduler(self.client.runtime().handle());
                return Arc::clone(existing);
            }
        }
        let opened = if self.persist_account_stores {
            FabushiLocalHarness::open_for_shell(
                &self.app_root_dir,
                &self.preferences_dir,
                scope_slug.clone(),
            )
            .or_else(|_| {
                FabushiLocalHarness::open_ephemeral(
                    &self.app_root_dir,
                    &self.preferences_dir,
                    scope_slug.clone(),
                )
            })
        } else {
            FabushiLocalHarness::open_ephemeral(
                &self.app_root_dir,
                &self.preferences_dir,
                scope_slug.clone(),
            )
        };
        let harness = Arc::new(opened.expect("open FabushiLocalHarness ephemeral fallback"));
        if let Some(ref orch) = self.bot_browser.orchestrator {
            harness.attach_browser_orchestrator(Arc::clone(orch));
        }
        let driver = Arc::new(
            crate::views::app_shell::desktop_feed_driver::DesktopCompositeFeedDriver::new(
                Arc::clone(&self.bot_browser.shared_local_fabushi),
                Arc::clone(&self.client),
                feed_user_id,
                feed_lang,
            ),
        );
        driver.set_author_identity(feed_author);
        harness.bind_desktop_feed_driver(&driver);
        harness.feed_service().set_driver(
            Arc::clone(&driver) as Arc<dyn fabushi_harness::feed::FeedGenerationDriver>
        );
        self.bot_browser.desktop_feed_driver = Some(driver);
        if let Some(ref host) = self.bot_browser.local_fabushi {
            host.attach_feed_service(Arc::clone(harness.feed_service()));
        }
        if self.persist_account_stores {
            let _ = harness.start_workflow_scheduler_on(self.client.runtime().handle());
        }
        harness.start_autonomous_feed_scheduler(self.client.runtime().handle());
        self.fabushi_harness = Some(Arc::clone(&harness));
        harness
    }

    pub(crate) fn whats_new_storage_dir(&self) -> PathBuf {
        if self.persist_account_stores {
            self.storage_layout().ensure_global_dir()
        } else {
            self.app_root_dir.clone()
        }
    }

    pub fn active_account_scope_slug(&self) -> Option<String> {
        if let Some(ref scope) = self.active_account_scope {
            return Some(scope.slug.clone());
        }
        self.session_sync
            .user_id
            .filter(|&uid| uid > 0)
            .map(|uid| AccountScopeKey::new(&self.client.config.server_url, uid).slug)
    }

    fn load_stored_session_for_shell(&self) -> Option<StoredSession> {
        if !self.persist_account_stores {
            return None;
        }
        self.storage_layout()
            .load_active_session(&self.client.config.server_url)
    }

    fn save_stored_session_for_shell(&self, session: &StoredSession, display_name: Option<&str>) {
        if !self.persist_account_stores {
            return;
        }
        let _ = self
            .storage_layout()
            .save_active_session(session, display_name);
    }

    fn clear_stored_session_for_shell(&self, scope: Option<&AccountScopeKey>) {
        if !self.persist_account_stores {
            return;
        }
        let layout = self.storage_layout();
        if let Some(sc) = scope {
            layout.remove_account_session(sc);
        } else {
            layout.deactivate_active_account();
        }
    }

    /// Triggers a single deferred redraw right after `CONNECTING_BANNER_GRACE_MS` so the
    /// floating connecting pill appears smoothly only if the connection is still pending.
    pub(crate) fn schedule_connecting_banner_grace_refresh(&self, cx: &mut Context<Self>) {
        let delay = std::time::Duration::from_millis(
            crate::views::app_shell::window_connecting_widget::CONNECTING_BANNER_GRACE_MS + 50,
        );
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor().timer(delay).await;
                let _ = weak_shell.update(app, |shell, cx| {
                    if shell.window_runtime.connecting_widget.is_visible {
                        cx.notify();
                    }
                });
            },
        )
        .detach();
    }

    /// Synchronously hydrates folders, contacts, cached dialogs, rich metadata, message histories,
    /// and optional last-active chat from SQLite-backed `LocalStore` for Frame-0 rendering.
    /// Returns `(hydrated_dialogs, restored_active_chat_id)`.
    fn hydrate_workspace_from_local_store(
        &mut self,
        user_id: u64,
        restore_last_chat: bool,
        cx: &mut Context<Self>,
    ) -> (bool, Option<u64>) {
        let cached_folders = self.client.local_store.get_folders();
        if !cached_folders.is_empty() {
            crate::views::app_shell::shell_settings_sync::apply_folders_to_shell(
                self,
                &cached_folders,
                cx,
            );
        }

        let cached_contacts = self.client.local_store.get_cached_contacts();
        if !cached_contacts.is_empty() {
            let rows =
                crate::views::app_shell::shell_actions::contacts_to_modal_rows(&cached_contacts);
            let contact_cids: std::collections::HashSet<u64> = cached_contacts
                .iter()
                .filter(|c| !c.is_bot)
                .filter_map(|c| c.chat_id.map(|cid| cid as u64))
                .collect();
            self.session_sync.contacts_list = cached_contacts;
            self.sidebar.update(cx, |sb, _| {
                sb.contact_chat_ids = contact_cids;
            });
            self.modal_container
                .update(cx, |m, _| m.dialog.sync_contacts(rows));
        }

        if let Some(max_local_id) = self
            .client
            .local_store
            .max_any_local_message_id(crate::views::BOT_ASSIST_LOCAL_MSG_ID_BASE)
        {
            self.bot_browser
                .ensure_next_local_msg_id_above(max_local_id);
        }

        let mut cached_dialogs = self.client.local_store.get_cached_dialog_summaries();
        if cached_dialogs.is_empty() {
            return (false, None);
        }
        let mut cached_rich_list: Vec<_> = self
            .client
            .local_store
            .get_cached_rich_chats()
            .into_values()
            .collect();
        self.apply_bot_avatar_overrides_to_rich_chats(&mut cached_rich_list);
        let cached_rich_map: std::collections::HashMap<u64, _> = cached_rich_list
            .into_iter()
            .filter_map(|rc| (rc.chat_id > 0).then(|| (rc.chat_id as u64, rc)))
            .collect();
        for dlg in &mut cached_dialogs {
            if let Some(rc) = cached_rich_map.get(&dlg.chat_id) {
                let is_direct_bot = rc.is_bot
                    && !rc.is_group
                    && !rc.is_channel
                    && !matches!(rc.chat_type, 1 | 2 | 3 | 5);
                if is_direct_bot {
                    let rc_title_opt = (!rc.title.trim().is_empty()).then_some(rc.title.as_str());
                    if let Some(canonical) = Self::resolve_canonical_bot_chat_title(
                        dlg.chat_id,
                        &dlg.title,
                        rc.peer_display_name.as_deref().or(rc_title_opt),
                        None,
                    ) {
                        dlg.title = canonical;
                    }
                }
            }
        }
        let mut cached_histories = self.client.local_store.list_cached_chat_histories();
        let all_persisted_locals = self.client.local_store.list_all_local_chat_messages();
        let mut decoded_locals_by_chat: std::collections::HashMap<
            u64,
            (Vec<crate::views::MessageItemModel>, Vec<(u64, u64, i64)>),
        > = std::collections::HashMap::with_capacity(all_persisted_locals.len());
        for (cid, entries) in &all_persisted_locals {
            let (models, anchors) =
                crate::views::app_shell::shell_truth::decode_persisted_local_chat_messages(entries);
            if !models.is_empty() {
                self.bot_browser
                    .register_hydrated_local_messages(*cid, &models);
                decoded_locals_by_chat.insert(*cid, (models, anchors));
            }
        }
        let all_side_chat_threads = self.client.local_store.list_all_side_chat_threads();
        let raw_side_chat_messages = self.client.local_store.list_all_side_chat_messages();
        let mut decoded_side_chat_messages: std::collections::HashMap<
            (u64, String),
            Vec<crate::views::MessageItemModel>,
        > = std::collections::HashMap::with_capacity(raw_side_chat_messages.len());
        for ((cid, tid), rows) in raw_side_chat_messages {
            let mut decoded: Vec<crate::views::MessageItemModel> = Vec::with_capacity(rows.len());
            for row in rows {
                if let Ok(model) =
                    serde_json::from_str::<crate::views::MessageItemModel>(&row.payload_json)
                {
                    decoded.push(model);
                }
            }
            if !decoded.is_empty() {
                self.bot_browser
                    .register_hydrated_local_messages(cid, &decoded);
            }
            decoded_side_chat_messages.insert((cid, tid), decoded);
        }
        let all_pending_bot_archives = self.client.local_store.list_all_pending_local_bot_archives();
        let pending_outbox_records = self
            .client
            .outbox_worker()
            .store()
            .list_pending_or_in_flight()
            .unwrap_or_default();
        let my_name_hydrate = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Me".to_string());
        let my_initials_hydrate = derive_initials(&my_name_hydrate);
        let my_color_hydrate =
            crate::views::app_shell::shell_actions::peer_avatar_color(user_id);
        let mut pending_outbox_by_chat: std::collections::HashMap<
            u64,
            Vec<crate::views::MessageItemModel>,
        > = std::collections::HashMap::new();
        for rec in pending_outbox_records {
            let Ok(cid) = u64::try_from(rec.chat_id) else {
                continue;
            };
            if cid == 0 || rec.client_nonce == 0 {
                continue;
            }
            let text = rec
                .decode_request()
                .ok()
                .and_then(|req| {
                    req.text
                        .filter(|t| !t.trim().is_empty())
                        .or_else(|| match req.content {
                            Some(gpui_telegram_proto::message::MessageContent::Text {
                                text,
                                ..
                            }) if !text.trim().is_empty() => Some(text),
                            _ => None,
                        })
                })
                .unwrap_or_else(|| rec.text_preview.clone());
            if text.trim().is_empty() {
                continue;
            }
            self.session_sync
                .pending_outgoing_nonces
                .insert(rec.client_nonce, cid);
            pending_outbox_by_chat.entry(cid).or_default().push(
                crate::views::MessageItemModel {
                    id: rec.client_nonce,
                    sender_id: user_id,
                    sender_name: my_name_hydrate.clone(),
                    avatar_initials: my_initials_hydrate.clone(),
                    avatar_color: my_color_hydrate,
                    direction: crate::views::stage::cards::MessageDirection::Outgoing,
                    timestamp: crate::views::app_shell::shell_truth::format_authoritative_timestamp(
                        Some(rec.created_at_ms),
                    ),
                    delivery_status: crate::views::stage::cards::DeliveryStatus::Sending,
                    reply_to: None,
                    reactions: Vec::new(),
                    content: crate::views::MessageContent::Text {
                        text,
                        is_edited: false,
                    },
                    bot_keyboard: None,
                    is_pinned: false,
                },
            );
        }
        let last_active_chat_id = if restore_last_chat {
            self.client.local_store.get_last_active_chat_id()
        } else {
            None
        };
        let lang_for_hydrate = self.active_lang_id().to_string();
        for (&cid, snap) in cached_histories.iter_mut() {
            if !snap.messages.is_empty() {
                let raw = std::mem::take(&mut snap.messages);
                let (visible, _, _) =
                    crate::views::app_shell::shell_e2ee::preprocess_historical_messages(
                        self.client.e2ee_manager(),
                        &mut self.e2ee_state,
                        &self.client.local_store,
                        cid,
                        raw,
                        &lang_for_hydrate,
                    );
                snap.messages = visible;
            }
        }

        for (&cid, rc) in &cached_rich_map {
            self.session_sync.rich_chats_by_id.insert(cid, rc.clone());
            if let Some(pid) = rc.peer_user_id.filter(|&pid| pid > 0) {
                self.session_sync.chat_peer_user_ids.insert(cid, pid);
            }
        }

        let mut restored_chat_id: Option<u64> = None;
        self.sidebar.update(cx, |sb, sb_cx| {
            self.stage.update(sb_cx, |st, st_cx| {
                self.inspector.update(st_cx, |insp, insp_cx| {
                    let _ = apply_authoritative_chat_list(sb, st, insp, &cached_dialogs);
                    for c in &cached_dialogs {
                        if c.is_bot.unwrap_or(false) {
                            sb.bot_ids.insert(c.chat_id);
                        }
                    }
                    for (&cid, rc) in &cached_rich_map {
                        if rc.is_bot {
                            sb.bot_ids.insert(cid);
                            let has_avatar = rc
                                .peer_avatar_shape
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty())
                                || rc
                                    .peer_avatar_color
                                    .as_deref()
                                    .is_some_and(|c| !c.trim().is_empty());
                            if has_avatar {
                                let agent_id = rc
                                    .peer_agent_id
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("bot-{cid}"));
                                let shape = rc.peer_avatar_shape.clone().unwrap_or_default();
                                let color = rc.peer_avatar_color.clone().unwrap_or_default();
                                let color_rgb =
                                    crate::components::avatar::parse_fabushi_hex_color(&color)
                                        .unwrap_or(0x3B93F0);
                                sb.bot_fabushi_visuals
                                    .insert(cid, (shape.clone(), color_rgb));
                                sb.bot_grok_avatars.insert(
                                    cid,
                                    crate::views::chat_sidebar::BotGrokAvatarVisual {
                                        agent_id,
                                        shape,
                                        color,
                                        execution_state: "idle".to_string(),
                                    },
                                );
                            }
                        }
                        if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == cid) {
                            d.is_pinned = rc.is_pinned;
                            d.is_muted = rc.is_muted;
                        }
                        if rc.is_archived {
                            if !sb.archived_ids.contains(&cid) {
                                sb.archived_ids.push(cid);
                            }
                        } else {
                            sb.archived_ids.retain(|&x| x != cid);
                        }
                    }
                    // Hydrate persisted Side Chat tabs, active thread selections, and message
                    // timelines BEFORE `select_authoritative_dialog` so restoring `last_active_chat_id`
                    // paints the exact active Side Chat on Frame 0 without Main Chat ever clobbering it.
                    for (cid, threads) in &all_side_chat_threads {
                        if threads.is_empty() {
                            continue;
                        }
                        let tabs: Vec<(String, String)> = threads
                            .iter()
                            .map(|t| (t.thread_id.clone(), t.title.clone()))
                            .collect();
                        let active_tid = threads
                            .iter()
                            .find(|t| t.is_active)
                            .map(|t| t.thread_id.clone());
                        st.chat_thread_tabs.insert(*cid, tabs);
                        if let Some(tid) = active_tid {
                            st.chat_active_thread_ids.insert(*cid, tid);
                        } else {
                            st.chat_active_thread_ids.remove(cid);
                        }
                    }
                    for ((cid, tid), decoded) in decoded_side_chat_messages {
                        for model in &decoded {
                            if model.id > 0 && !model.is_local_only() {
                                st.side_chat_server_msg_owners
                                    .insert((cid, model.id), tid.clone());
                            }
                        }
                        st.thread_messages.insert((cid, tid), decoded);
                    }
                    for (locals, _) in decoded_locals_by_chat.values() {
                        st.mark_hydrated_browser_cards(locals);
                    }
                    for d in &mut sb.dialogs {
                        if d.avatar_initials.is_empty() || d.avatar_initials == "?" {
                            let fixed = derive_initials(&d.peer_name);
                            if !fixed.is_empty() {
                                d.avatar_initials = fixed;
                            }
                        }
                        let remote_models = cached_histories
                            .get(&d.id)
                            .filter(|snap| !snap.messages.is_empty())
                            .map(|snap| {
                                build_cached_history_models(
                                    &snap.messages,
                                    &snap.rich_messages,
                                    user_id,
                                    &d.peer_name,
                                    &d.avatar_initials,
                                    d.avatar_color,
                                )
                            })
                            .unwrap_or_default();
                        let mut provisional_tail: Vec<crate::views::MessageItemModel> =
                            pending_outbox_by_chat.remove(&d.id).unwrap_or_default();
                        if let Some(pending_bots) = all_pending_bot_archives.get(&d.id) {
                            for entry in pending_bots {
                                st.pending_local_bot_nonces.insert(entry.client_nonce);
                                provisional_tail.push(Self::build_pending_bot_archive_model(
                                    entry,
                                    &d.peer_name,
                                    &d.avatar_initials,
                                    d.avatar_color,
                                ));
                            }
                        }
                        let persisted_locals = if let Some((locals, anchors)) =
                            decoded_locals_by_chat.get(&d.id)
                        {
                            for &(mid, anchor_id, created_ms) in anchors {
                                st.local_message_anchors
                                    .entry(mid)
                                    .or_insert((anchor_id, created_ms));
                            }
                            locals.as_slice()
                        } else {
                            &[]
                        };
                        if !remote_models.is_empty()
                            || !provisional_tail.is_empty()
                            || !persisted_locals.is_empty()
                        {
                            let existing_in_mem =
                                st.chat_histories.get(&d.id).cloned().unwrap_or_default();
                            let merged_locals =
                                crate::views::app_shell::shell_truth::collect_unique_local_only_messages([
                                    existing_in_mem.as_slice(),
                                    persisted_locals,
                                ]);
                            let reconciled =
                                crate::views::app_shell::shell_truth::reconcile_remote_and_local_messages(
                                    remote_models,
                                    provisional_tail,
                                    merged_locals,
                                    &st.local_message_anchors,
                                );
                            st.chat_histories.insert(d.id, reconciled);
                        }
                    }
                    sb.recompute_folder_badges();

                    if let Some(cid) = last_active_chat_id {
                        if select_authoritative_dialog(sb, st, insp, cid) {
                            restored_chat_id = Some(cid);
                            if let Some(d) = sb.dialogs.iter().find(|d| d.id == cid) {
                                st.is_muted_chat = d.is_muted;
                                st.is_pinned_chat = d.is_pinned;
                            }
                            if let Some(rc) = cached_rich_map.get(&cid) {
                                st.is_muted_chat = rc.is_muted;
                                st.is_pinned_chat = rc.is_pinned;
                                st.is_peer_blocked = rc.is_blocked;
                                st.is_bot_chat = rc.is_bot;
                                st.is_group_chat =
                                    rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3);
                                st.is_saved_messages = rc.chat_type == 5
                                    || rc.kind.as_deref() == Some("saved")
                                    || (rc.chat_type == 0
                                        && rc.peer_user_id.is_none()
                                        && rc.members_count <= 1
                                        && !rc.is_bot);
                                st.message_ttl_seconds = rc.message_ttl_seconds;
                                if st.is_group_chat
                                    && rc.members_count > 0
                                    && st.chat_subtitle.trim().is_empty()
                                {
                                    st.chat_subtitle = if lang_for_hydrate.starts_with("zh") {
                                        format!("{} 位成员", rc.members_count)
                                    } else {
                                        format!("{} members", rc.members_count)
                                    };
                                }
                            }
                            if st.is_viewing_main_chat(cid)
                                && st.messages.is_empty()
                                && !st.show_bot_start_bar
                            {
                                st.is_loading_history = true;
                            } else {
                                st.is_loading_history = false;
                            }
                            let (_, media, files, links, voices) =
                                crate::views::app_shell::shell_actions::map_stage_media_to_gallery(
                                    &st.messages,
                                );
                            insp.sync_shared_content(media, files, links, voices, Vec::new());
                            insp_cx.notify();
                        }
                    }
                });
                st_cx.notify();
            });
            sb_cx.notify();
        });
        self.overlays.last_sidebar_selection_revision = self.sidebar.read(cx).selection_revision;

        if let Some(cid) = restored_chat_id {
            let (viewing_main, restored_side_label) = {
                let st = self.stage.read(cx);
                (
                    st.is_viewing_main_chat(cid),
                    st.active_thread_label().map(str::to_string),
                )
            };
            self.composer.update(cx, |c, ccx| {
                c.set_side_chat_placeholder(restored_side_label);
                ccx.notify();
            });
            if viewing_main {
                let cached_draft = if self.is_e2ee_chat(cid)
                    || crate::views::app_shell::ShellE2eeState::is_e2ee_chat_in_local_store(
                        &self.client.local_store,
                        cid,
                    ) {
                    String::new()
                } else {
                    self.client
                        .local_store
                        .get_draft(ChatId(cid as i64))
                        .map(|d| d.text)
                        .unwrap_or_default()
                };
                if !cached_draft.is_empty() {
                    self.session_sync
                        .last_draft_text_by_chat
                        .insert(cid, cached_draft.clone());
                    self.sidebar
                        .update(cx, |sb, _| sb.set_draft(cid, cached_draft.clone()));
                    self.composer.update(cx, |c, _| {
                        if !c.is_compose_isolated {
                            c.set_text(cached_draft);
                        }
                    });
                }
            }
        }

        (true, restored_chat_id)
    }

    pub(crate) fn reset_conversation_views(
        &mut self,
        srv_url: &str,
        username: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.update(cx, |sb, sb_cx| {
            let had_sb_tracked = sb.search_focused
                || sb.is_plus_menu_open
                || sb.is_contacts_modal_open
                || sb.active_creation_modal.is_some()
                || sb.is_account_popover_open
                || !sb.compose_recipient_query.is_empty();
            self.stage.update(sb_cx, |st, st_cx| {
                let had_st_tracked = st.search_open || st.active_bot_card_field.is_some();
                self.inspector.update(st_cx, |insp, insp_cx| {
                    let had_insp_tracked = insp.is_bot_input_active();
                    reset_account_conversation_views(sb, st, insp, srv_url, username);
                    sb.contacts_search_query.clear();
                    sb.creation_primary_input.clear();
                    sb.creation_secondary_input.clear();
                    sb.creation_tertiary_input.clear();
                    sb.pending_add_contact_request = None;
                    sb.pending_create_group_request = None;
                    sb.pending_open_new_channel = false;
                    if had_insp_tracked {
                        insp_cx.notify();
                    }
                });
                if had_st_tracked {
                    st_cx.notify();
                }
            });
            if had_sb_tracked {
                sb_cx.notify();
            }
        });
        self.overlays.last_sidebar_selection_revision = self.sidebar.read(cx).selection_revision;
    }

    /// Resets all account/chat-scoped state on `CanonicalComposer` (draft, IME, undo/redo,
    /// reply/edit, attachments, bot menu/commands/keyboard, send-as, mentions, isolation, focus)
    /// across logout / account-switch boundaries while preserving theme/locale/editor prefs.
    pub(crate) fn reset_composer_for_account_boundary(&mut self, cx: &mut Context<Self>) {
        self.composer.update(cx, |c, ccx| {
            let had_state = c.is_input_focused
                || c.is_compose_isolated
                || c.ime_machine.is_composing_or_committed()
                || !c.text().is_empty()
                || c.replying_to.is_some()
                || c.editing_message.is_some()
                || !c.editor.attachments.is_empty()
                || !c.editor.undo_stack.is_empty()
                || !c.editor.redo_stack.is_empty()
                || c.bot_keyboard.has_markup()
                || c.is_bot_keyboard_open
                || !c.send_as_options.is_empty()
                || c.selected_send_as_peer_id.is_some()
                || c.bot_menu_controls.is_active
                || !c.bot_slash_commands.is_empty()
                || c.hermes_slash_enabled
                || !c.attach_mini_apps.is_empty()
                || !c.autocomplete.all_mention_candidates.is_empty()
                || c.compose_placeholder_override.is_some()
                || c.compose_send_disabled
                || c.is_emoji_picker_open
                || c.is_formatting_open
                || c.attachments_drawer.is_open
                || c.submitted_message.is_some()
                || c.submitted_attachment.is_some()
                || c.pending_attached_files.is_some()
                || c.pending_launch_miniapp.is_some()
                || c.pending_bot_keyboard_press.is_some();

            c.is_compose_isolated = false; // MUST precede set_send_as_options!
            c.is_input_focused = false;
            c.ime_machine.on_ime_cancel();
            c.clear();
            c.cancel_reply_or_edit();
            c.editor.selection_anchor = None;
            c.editor.undo_stack.clear();
            c.editor.redo_stack.clear();
            c.editor.attachments.clear();
            c.editor.send_options_open = false;
            c.editor.send_silent = false;
            c.editor.scheduled_at_secs = None;
            c.editor.selector_search_focused = false;
            c.submitted_message = None;
            c.submitted_attachment = None;
            c.pending_send_silent = None;
            c.pending_schedule_message = None;
            c.pending_edit_commit = None;
            c.pending_attached_files = None;
            c.pending_send_sticker_emoji = None;
            c.pending_send_dice = None;
            c.pending_send_gif = None;
            c.pending_open_poll_modal = false;
            c.pending_open_location_modal = false;
            c.pending_open_contact_modal = false;
            c.pending_launch_miniapp = None;
            c.pending_bot_keyboard_press = None;
            c.clear_bot_menu(Some(ccx));
            c.clear_bot_slash_commands();
            c.set_hermes_slash_enabled(false);
            c.hermes_ac_pinned_by_button = false;
            c.bot_ac_pinned_by_button = false;
            c.set_attach_mini_apps(Vec::new(), 0);
            c.clear_bot_reply_keyboard();
            c.set_send_as_options(Vec::new(), None);
            c.set_compose_placeholder_override(None);
            c.set_compose_send_disabled(false);
            c.autocomplete.mention_rows.clear();
            c.autocomplete.all_mention_candidates.clear();
            c.autocomplete.mention_role_hints.clear();
            c.tabbed_selector.search_query.clear();
            c.attachments_drawer.close();
            c.is_emoji_picker_open = false;
            c.is_formatting_open = false;
            c.formatting_bar.is_visible = false;
            c.context_ref_hint_open = false;
            c.voice_gesture.cancel();
            c.voice_gesture.waveform_samples.clear();
            c.sync_autocomplete();
            if had_state {
                ccx.notify();
            }
        });
        self.prev_composer_focused.set(false);
    }

    pub(crate) fn reset_tasks_workspace_for_account_boundary(&mut self, cx: &mut Context<Self>) {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        self.tasks_workspace.update(cx, |w, wcx| {
            let fh = w.focus_handle.take();
            *w = GlobalTasksWorkspace::new_live(pal, &lang);
            w.focus_handle = fh;
            wcx.notify();
        });
    }

    /// Resets all account-scoped state on `NavRail` (badges, archive badge/visibility,
    /// custom folders, connection status, identity labels, active destination, and pending
    /// action flags) without touching `nav_rail.rs`, while preserving theme palette and locale.
    pub(crate) fn reset_nav_rail_for_logout_or_account_switch(&mut self, cx: &mut Context<Self>) {
        let cur_trigger = self.nav_rail.update(cx, |r, rcx| {
            for item in &mut r.items {
                item.unread_badge = 0;
            }
            r.archive_unread_count = 0;
            r.show_archive_in_rail = false;
            r.is_connected = false;
            r.set_folders(Vec::new());
            r.active_folder_id = None;
            r.logout_requested = false;
            r.menu_open_requested = false;
            r.archive_open_requested = false;
            r.theme_toggle_requested = false;
            r.selected_folder_requested = None;
            r.set_account("?", "");
            r.set_active_destination(NavDestination::Chats);
            rcx.notify();
            r.trigger_counter
        });
        self.last_handled_nav_dest = Some(NavDestination::Chats);
        self.last_handled_nav_trigger = cur_trigger;
    }

    /// Stops any active Settings microphone test capture and silently resets `SettingsRouter`
    /// back to `Main` whenever transitioning `self.active_panel` away from `Settings`.
    pub(crate) fn cleanup_settings_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if self.active_panel == ActiveWorkspacePanel::Settings {
            self.stop_settings_mic_test_capture(cx);
            self.settings_router
                .update(cx, |r, rcx| r.close_silent(rcx));
        }
    }

    /// Programmatically syncs `NavRail` to `dest` and updates BOTH `last_handled_nav_dest` and
    /// `last_handled_nav_trigger` so `observe_nav_rail_entity` never fires a stale panel bounce.
    pub(crate) fn sync_nav_rail_destination_silent(
        &mut self,
        dest: NavDestination,
        cx: &mut Context<Self>,
    ) {
        self.last_handled_nav_dest = Some(dest);
        let nav_trigger = self.nav_rail.update(cx, |r, rcx| {
            if r.active_destination != dest {
                r.set_active_destination(dest);
                rcx.notify();
            }
            r.trigger_counter
        });
        self.last_handled_nav_trigger = nav_trigger;
    }

    fn reload_preferences_from_dir(
        &mut self,
        dir: &Path,
        inherit_prelogin_theme_and_lang: bool,
        cx: &mut Context<Self>,
    ) {
        let _ = std::fs::create_dir_all(dir);
        self.preferences_dir = dir.to_path_buf();
        let mut storage = Localstorage::new(dir);
        let _ = storage.start();
        let prefs_file = dir.join("preferences.json");
        let mut prefs = AppPreferences::load(dir, &storage);
        if inherit_prelogin_theme_and_lang && !prefs_file.exists() {
            prefs.appearance.theme_mode = self.preferences.appearance.theme_mode;
            prefs.localization.language_code = self.preferences.localization.language_code.clone();
            prefs.keep_awake_when_locked = self.preferences.keep_awake_when_locked;
        }
        self.local_storage = storage;
        self.preferences = prefs;

        let is_zh = self
            .preferences
            .localization
            .language_code
            .starts_with("zh");
        let radius = self.preferences.appearance.bubble_radius;
        let system_mode = self
            .last_window_appearance
            .map(tdesktop_mode_for_window_appearance);
        let (mode, raw_pal) =
            compute_shell_palette(&self.preferences, system_mode, None, radius, None);
        self.theme_state.theme_mode = mode;
        self.theme_state.is_chinese_locale = is_zh;
        self.theme_state.bubble_radius_px = radius;
        self.theme_state.palette = raw_pal;
        self.ensure_openbot_chrome_palette(cx);

        self.composer.update(cx, |comp, _| {
            comp.send_on_enter = self.preferences.appearance.send_on_enter;
            comp.suggest_stickers_by_emoji = self.preferences.appearance.suggest_stickers_by_emoji;
            comp.loop_animated_stickers = self.preferences.appearance.loop_animated_stickers;
            comp.stickers_list.loop_animated = self.preferences.appearance.loop_animated_stickers;
        });
        self.stage.update(cx, |st, _| {
            st.loop_animated_stickers = self.preferences.appearance.loop_animated_stickers;
            st.blur_wallpaper = self.preferences.appearance.blur_wallpaper;
        });
        self.sidebar.update(cx, |sb, _| {
            sb.openbot_width = crate::views::chat_sidebar::OPENBOT_SIDEBAR_DEFAULT_WIDTH;
            sb.is_sidebar_closed = false;
            sb.set_collapsed(self.preferences.appearance.sidebar_collapsed);
            let _ = sb.load_openbot_width_prefs(dir);
            sb.folder_tags_enabled = self.preferences.folder_tags_enabled;
            sb.set_notification_badge_rules(
                self.preferences.notifications.badge_count_messages,
                self.preferences.notifications.include_muted_in_badge,
            );
        });
        let pins = load_page_rail_pins(dir);
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.reset_for_account_boundary(pins);
            scx.notify();
        });
        self.overlays.is_passcode_locked = self.has_local_passcode_configured();
        self.sync_theme_and_locale_to_views(cx);
        self.hydrate_settings_from_preferences(cx);
        self.sync_keep_awake_from_preferences(cx);
    }

    fn bind_account_storage_dir(&mut self, scope: &AccountScopeKey, cx: &mut Context<Self>) {
        let prev_scope_was_none = self.active_account_scope.is_none();
        let prev_force_local = self.client.community().is_force_local();
        let keep_pinned_local_client = prev_force_local
            && prev_scope_was_none
            && self
                .client
                .local_store
                .owner_scope()
                .is_some_and(|(srv, uid)| {
                    uid == scope.user_id && ClientConfig::server_urls_match(&srv, &scope.server_url)
                });
        self.active_account_scope = Some(scope.clone());
        if !self.persist_account_stores {
            self.client
                .local_store
                .bind_account_scope(&scope.server_url, scope.user_id);
            return;
        }
        let layout = self.storage_layout();
        if keep_pinned_local_client {
            self.client
                .local_store
                .bind_account_scope(&scope.server_url, scope.user_id);
            let account_dir = layout.prepare_account_dir(scope);
            let dl_history_path = account_dir.join("downloads_history_v1.json");
            self.downloads_manager.update(cx, |dm, dcx| {
                dm.load_history(dl_history_path);
                dcx.notify();
            });
            return;
        }
        let account_dir = layout.prepare_account_dir(scope);
        let needs_reopen =
            self.client.local_store.cache_dir().as_deref() != Some(account_dir.as_path());
        if needs_reopen {
            let cfg = self.client.config.clone();
            let next_client = Arc::new(
                TelegramClient::open_with_dir(cfg.clone(), &account_dir)
                    .unwrap_or_else(|_| TelegramClient::new(cfg)),
            );
            if prev_force_local {
                next_client.community().set_force_local(true);
            }
            next_client
                .ws_transport
                .set_max_reconnect_attempts(next_client.config.max_reconnect_attempts);
            self.client = next_client;
            self.session_sync.ws_stream_started = false;
            let client_for_wizard = self.client.clone();
            self.auth_wizard.update(cx, |w, _| {
                w.client = client_for_wizard;
            });
            if let Some(ref handler) = self.remote_host.ipc_handler {
                handler.set_client(self.client.clone());
                handler.set_local_node_id(None);
            }
            self.spawn_ws_status_observer(cx);
        }
        self.client
            .local_store
            .bind_account_scope(&scope.server_url, scope.user_id);
        self.client.bind_persistent_identity_dir(&account_dir);
        let dl_history_path = account_dir.join("downloads_history_v1.json");
        self.downloads_manager.update(cx, |dm, dcx| {
            dm.load_history(dl_history_path);
            dcx.notify();
        });
        if self.preferences_dir != account_dir {
            self.reload_preferences_from_dir(&account_dir, true, cx);
        }
    }

    fn refresh_main_menu_accounts(
        &mut self,
        active_user_id: u64,
        active_display_name: &str,
        active_username: &str,
        cx: &mut Context<Self>,
    ) {
        let active_record =
            build_account_record(active_user_id, active_display_name, active_username, "", "");
        let accounts = if self.persist_account_stores {
            let srv = self.client.config.server_url.clone();
            let mut list: Vec<_> = self
                .storage_layout()
                .list_saved_accounts_for_server(&srv)
                .into_iter()
                .map(|entry| {
                    if entry.user_id == active_user_id {
                        active_record.clone()
                    } else {
                        let name = if entry.display_name.trim().is_empty() {
                            entry.username.as_str()
                        } else {
                            entry.display_name.as_str()
                        };
                        build_account_record(entry.user_id, name, &entry.username, "", "")
                    }
                })
                .collect();
            if !list.iter().any(|a| a.account_id == active_user_id as u32) {
                list.insert(0, active_record);
            }
            list
        } else {
            vec![active_record]
        };
        self.main_menu_drawer.update(cx, |m, _| {
            m.accounts = accounts;
            m.active_account_id = active_user_id as u32;
        });
    }

    /// Hermetically tears down all active account in-memory workspaces, caches, background
    /// runtimes, remote sessions, overlays, and child view drafts across any account boundary
    /// (logout, account switch, add-account, or server URL switch).
    pub(crate) fn teardown_active_account_state(
        &mut self,
        clear_local_store: bool,
        cx: &mut Context<Self>,
    ) {
        self.persist_workspace_tab_session_now(cx);
        self.tab_session.reset_for_account_boundary();
        let srv_url = self.client.config.server_url.clone();
        self.fire_graceful_host_offline();
        self.client.stop_tailnet_mesh();
        let remote_engine = shared_remote_engine();
        let _ = remote_engine.hub.clear_sessions_for_account_teardown();
        for pty in remote_engine.pty_mux.list_sessions() {
            let _ = remote_engine.pty_mux.kill_session(&pty.session_id);
        }

        self.session_sync.reset_on_logout();
        self.active_account_scope = None;
        self.is_authenticated = false;
        self.clear_all_ime_preedits(cx);
        self.ime.clear_commit_fence();
        self.rtc_talk.reset_on_logout();
        self.audio_player_bar.update(cx, |bar, bcx| {
            bar.reset_for_account_boundary();
            bcx.notify();
        });
        self.downloads_manager.update(cx, |dm, dcx| {
            dm.reset_for_account_boundary();
            dcx.notify();
        });
        self.e2ee_state.reset_for_account_boundary();
        self.overlays.clear_overlays();
        self.overlays.is_passcode_locked = false;
        for ov in self.all_miniapp_entities() {
            ov.update(cx, |w, _| {
                w.close();
                w.set_account_scope_slug(None);
            });
        }
        self.miniapps.miniapp_overlay = None;
        self.sync_fapp_host_auth_delegate();
        self.miniapps.reset();
        self.floating_tabs.reset();
        let pip_wids: Vec<String> = self.cua_runtime.pip_windows.keys().cloned().collect();
        for wid in pip_wids {
            self.close_cua_pip_window_for(&wid, cx);
        }
        self.cua_runtime.reset();
        self.sidebar.update(cx, |sb, _| {
            sb.pending_drop_tab_to_chat = None;
            sb.floating_window_counts_by_chat.clear();
            sb.side_panel_tab_counts_by_chat.clear();
        });
        self.computers.reset_on_logout();
        if let Some(ref handler) = self.remote_host.ipc_handler {
            handler.set_local_node_id(None);
        }
        self.magpie_local.reset_on_logout();
        self.magpie_local.discovered_items.clear();
        self.magpie_local.bootstrapped_auth_generation = None;
        self.magpie_local.legacy_keepalive_generation = self
            .magpie_local
            .legacy_keepalive_generation
            .wrapping_add(1);
        self.magpie_local.active_legacy_subscription_id = None;
        self.magpie_local.active_legacy_model = None;
        self.sync_remote_tray_status(cx);
        if let Some(coding_rt) = self.coding_host.reset_on_logout() {
            let rt = self.client.runtime().clone();
            rt.spawn(async move {
                coding_rt.shutdown().await;
            });
        }
        if let Some(bw) = self.browser_workspace.take() {
            bw.update(cx, |w, wcx| {
                w.set_workspace_visible(false, wcx);
                w.set_occluded(true, wcx);
            });
        }
        self.openbot_workspace = None;
        self.apple_sidebar.update(cx, |sb, _| {
            sb.set_usage_ring_metrics(Vec::new());
            sb.set_credits_balance_label(None);
        });
        self.community_workspace = None;
        self.community_pending_share = None;
        self.community_ime_preedit_input_gen = None;
        if let Some(prev_harness) = self.fabushi_harness.take() {
            if let Some(slug) = prev_harness.account_scope_slug() {
                prev_harness.revoke_session_approvals(slug);
            }
        }
        if let Some(orch) = self.bot_browser.orchestrator.clone() {
            let rt = self.client.runtime().clone();
            rt.spawn(async move {
                let _ = orch.close_all_sessions().await;
            });
        }
        self.bot_browser.reset_on_logout();
        self.bot_fusion.reset_for_account_boundary();
        self.global_search_modal = None;
        self.command_palette = None;
        self.usage_dialog = None;
        self.overlay_stack.deactivate("command_palette");
        self.overlay_stack.deactivate("modal");
        self.session_go_limit_tray.update(cx, |t, tcx| {
            t.dismiss();
            tcx.notify();
        });
        self.session_free_limit_panel.update(cx, |p, pcx| {
            let _ = p.clear();
            pcx.notify();
        });
        self.tab_hint_state.cancel_tab_hints();
        self.flush_draft_journal_on_lifecycle(FlushReason::SessionEnd, cx);
        self.channel_create_dialog = None;
        self.chat_nav_history.clear();
        self.last_nav_observed_selection_rev = 0;
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.last_handled_nav_dest = Some(NavDestination::Chats);
        self.panel_state.reset();
        self.window_runtime.controller.clear_all_toasts();
        self.window_runtime.clear_session_user();
        self.window_runtime
            .set_connection_status(BannerConnectionStatus::Connected, None);
        self.scheduled_toast_id = None;
        self.last_observed_toast_chat_id = None;
        self.compose_isolation_snapshot = None;
        self.app.reset_session();
        self.reset_content_hub_for_logout_or_account_switch(cx);
        self.reset_composer_for_account_boundary(cx);
        self.reset_tasks_workspace_for_account_boundary(cx);
        self.tasks_workspace.update(cx, |w, wcx| {
            w.reset_on_logout();
            wcx.notify();
        });
        self.stop_settings_mic_test_capture(cx);
        self.settings_router.update(cx, |r, rcx| {
            if let Some(ap) = r.settings_ai_providers.clone() {
                ap.update(rcx, |sec, sec_cx| {
                    sec.reset_on_logout();
                    sec_cx.notify();
                });
            }
            if let Some(sm) = r.settings_main.clone() {
                sm.update(rcx, |main, mcx| {
                    main.sync_ai_providers_status(None, false);
                    mcx.notify();
                });
            }
            r.reset_for_logout_or_account_switch(rcx);
        });
        self.main_menu_drawer.update(cx, |m, _| {
            m.close();
            m.accounts.clear();
            m.active_account_id = 0;
        });
        self.modal_container.update(cx, |m, mcx| {
            let was_active = m.is_modal_active();
            m.reset_for_logout_or_account_switch();
            if was_active {
                mcx.notify();
            }
        });
        self.reset_nav_rail_for_logout_or_account_switch(cx);
        let default_pins_dir = if self.persist_account_stores {
            self.storage_layout().global_dir()
        } else {
            self.app_root_dir.clone()
        };
        let default_pins = load_page_rail_pins(&default_pins_dir);
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.reset_for_account_boundary(default_pins);
            scx.notify();
        });
        self.reset_conversation_views(&srv_url, None, cx);
        self.inspector.update(cx, |insp, _| insp.clear_ai_models());
        self.stage.update(cx, |st, _| st.clear_model_picker_state());
        if clear_local_store {
            self.client.local_store.clear_all();
        }
        self.client.clear_session();
        self.sync_auth_chrome_state(cx);
    }

    /// Binds an authenticated `AuthResponse`, opens WebSocket streaming, resets peer views,
    /// hydrates persisted cache synchronously for Frame-0 painting, triggers parallel server
    /// data syncs, and persists the session to disk.
    pub fn apply_authenticated_session(&mut self, auth: AuthResponse, cx: &mut Context<Self>) {
        self.apply_authenticated_session_with_vault(auth, None, cx);
    }

    /// Binds an authenticated `AuthResponse` together with optional in-memory Split-Key /
    /// Passwordless vault bootstrap credentials so the E2EE vault unlocks transparently.
    pub fn apply_authenticated_session_with_vault(
        &mut self,
        auth: AuthResponse,
        vault_bootstrap: Option<PendingAuthVaultBootstrap>,
        cx: &mut Context<Self>,
    ) {
        let srv_url = self.client.config.server_url.clone();
        let new_scope = AccountScopeKey::new(&srv_url, auth.user_id);
        let prev_user_id = self.session_sync.user_id;
        let prev_scope = self.active_account_scope.clone();
        let had_active_account = prev_scope.is_some() || prev_user_id.is_some();
        let is_user_switch = prev_user_id.is_some_and(|p| p != auth.user_id);
        let is_scope_boundary =
            prev_scope.as_ref() != Some(&new_scope) || prev_user_id != Some(auth.user_id);

        if had_active_account && is_scope_boundary {
            let clear_in_memory_store = !self.persist_account_stores && is_user_switch;
            self.teardown_active_account_state(clear_in_memory_store, cx);
        } else if !had_active_account && !self.tab_session.suppress_persist {
            self.persist_workspace_tab_session_now(cx);
            self.tab_session.reset_for_account_boundary();
            self.clear_guest_tab_surfaces_before_account_login(cx);
        }
        // Ensure a freshly signed-in session never inherits a stale remote kill-switch latch;
        // persisted `allow_assist` from the server will sync in `register_current_host_and_start_relay`.
        shared_remote_engine().reset_kill_switch();

        self.bind_account_storage_dir(&new_scope, cx);
        self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
        self.sync_settings_advanced_to_active_proxy(cx);
        self.session_sync.begin_session(
            auth.token.clone(),
            auth.session_id.clone(),
            auth.user_id,
            auth.username.clone(),
        );
        self.is_authenticated = true;
        self.overlays.login_modal_open = false;
        self.overlays.login_modal_title = None;
        self.overlays.login_modal_subtitle = None;
        self.clear_all_ime_preedits(cx);
        self.ime.clear_commit_fence();
        self.panel_state.reset();
        self.auth_wizard.update(cx, |w, wcx| {
            w.is_authenticated = true;
            w.is_authenticating = false;
            w.set_login_error(None);
            w.on_modal_closed(wcx);
        });
        self.client.set_auth_session(auth.clone());
        self.sync_fapp_host_auth_delegate();
        if let Some(ref handler) = self.remote_host.ipc_handler {
            handler.set_client(self.client.clone());
            if is_scope_boundary {
                handler.set_local_node_id(None);
            }
        }
        self.client.connect_ws();
        self.start_ws_inbound_stream(cx);

        if let Some(ref fname) = auth.first_name {
            if !fname.trim().is_empty() {
                self.client
                    .local_store
                    .set_cached_user_display_name(Some(fname.trim().to_string()));
            }
        }
        let cached_display_name = self.client.local_store.get_cached_user_display_name();
        let full_name = auth
            .first_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| cached_display_name.as_deref())
            .unwrap_or(auth.username.as_str())
            .to_string();
        let acc = build_account_record(auth.user_id, &full_name, &auth.username, "", "");
        self.app
            .bind_authenticated_session(auth.user_id, &full_name, "");
        self.window_runtime
            .bind_session_user(auth.user_id, &full_name, "");
        self.window_runtime
            .set_connection_status(BannerConnectionStatus::Connecting, None);
        self.schedule_connecting_banner_grace_refresh(cx);
        self.nav_rail.update(cx, |r, _| {
            r.set_account(&acc.avatar_initials, &acc.display_name)
        });

        self.save_stored_session_for_shell(
            &StoredSession {
                server_url: srv_url.clone(),
                user_id: auth.user_id,
                username: auth.username.clone(),
                token: auth.token.clone(),
                session_id: auth.session_id.clone(),
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            },
            Some(&full_name),
        );
        self.refresh_main_menu_accounts(auth.user_id, &full_name, &auth.username, cx);

        self.session_sync.clear_message_tracking();
        self.reset_conversation_views(&srv_url, Some(&auth.username), cx);
        self.sync_auth_chrome_state(cx);
        if self.overlays.is_passcode_locked {
            self.blur_composer_and_cancel_ime(cx);
        }
        let init_comp_focused = self.composer.read(cx).is_input_focused
            && self.is_chats_inline_unoccluded(cx)
            && !self.should_hide_composer(cx);
        self.prev_composer_focused.set(init_comp_focused);
        self.maybe_start_auto_whats_new(cx);

        self.e2ee_state
            .hydrate_from_local_store(&self.client.local_store);
        let restore_last_chat = self.persist_account_stores || prev_user_id.is_none();
        let (hydrated_dialogs, restored_chat_id) =
            self.hydrate_workspace_from_local_store(auth.user_id, restore_last_chat, cx);
        if !hydrated_dialogs {
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.is_loading_dialogs = true;
                sb_cx.notify();
            });
            self.stage.update(cx, |st, st_cx| {
                st.is_loading_workspace = true;
                st_cx.notify();
            });
        }
        if is_scope_boundary {
            if self.persist_account_stores {
                let prefs_dir = self.preferences_dir.clone();
                self.restore_workspace_tab_session_from_dir(&prefs_dir, cx);
            } else {
                self.tab_session.suppress_persist = false;
            }
        }

        self.bootstrap_e2ee_on_session_auth(cx);
        self.refresh_chats(cx);
        if let Some(cid) = restored_chat_id {
            self.load_historical_messages(cid, cx);
        }
        self.flush_pending_local_bot_archives(cx);
        self.refresh_folders(cx);
        self.refresh_contacts(cx);
        self.refresh_stories(cx);
        self.refresh_wallet(cx);
        self.refresh_settings_truth(cx);
        self.refresh_tasks_and_mcp(cx);
        self.refresh_hermes_commands(cx);
        self.refresh_content_hub_on_login(cx);
        self.register_current_host_and_start_relay(cx);
        if let Some(prev_rt) = self.coding_host.runtime.as_ref() {
            if prev_rt.owner_user_id() != auth.user_id {
                if let Some(old_rt) = self.coding_host.reset_on_logout() {
                    self.client.runtime().spawn(async move {
                        old_rt.shutdown().await;
                    });
                }
            }
        }
        self.coding_host.registered_for_auth_gen = None;
        let harness = self.ensure_fabushi_harness();
        let rt_handle = self.client.runtime().handle().clone();
        harness.start_autonomous_feed_scheduler(&rt_handle);
        if let Err(err) = harness.start_proactive_scheduler(&rt_handle) {
            eprintln!("[AppShell] Failed to start local proactive butler scheduler at login: {err}");
        }
        self.ensure_feed_event_listener(cx);
        self.ensure_proactive_event_listener(cx);
        self.ensure_coding_host_runtime(cx);
        self.announce_coding_host_to_server(cx);
        self.bootstrap_local_bot_browser_and_vault_with_auth(vault_bootstrap, cx);
        cx.notify();
    }

    /// Enters the login flow to add another account without revoking or deleting the currently
    /// signed-in account's isolated local store or registry entry.
    pub fn begin_add_account(&mut self, cx: &mut Context<Self>) {
        self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
        self.teardown_active_account_state(!self.persist_account_stores, cx);
        if self.persist_account_stores {
            self.storage_layout().deactivate_active_account();
            let cfg = self.client.config.clone();
            let fresh_client = Arc::new(TelegramClient::new(cfg));
            fresh_client
                .ws_transport
                .set_max_reconnect_attempts(fresh_client.config.max_reconnect_attempts);
            self.client = fresh_client;
            self.session_sync.ws_stream_started = false;
            if let Some(ref handler) = self.remote_host.ipc_handler {
                handler.set_client(self.client.clone());
                handler.set_local_node_id(None);
            }
            self.spawn_ws_status_observer(cx);
            let global_dir = self.storage_layout().ensure_global_dir();
            self.reload_preferences_from_dir(&global_dir, false, cx);
        }
        let reset_client = self.client.clone();
        self.auth_wizard.update(cx, |w, wcx| {
            w.reset_after_logout(reset_client);
            wcx.notify();
        });
        self.sync_settings_advanced_to_active_proxy(cx);
        self.sync_auth_chrome_state(cx);
        let lang = self.active_lang_id();
        self.open_login_modal(
            Some(tr_str(lang, "添加新账号", "Add Another Account").to_string()),
            Some(
                tr_str(
                    lang,
                    "登录另一个 Fabushi 账号，现有账号本地数据将被保留",
                    "Sign in to another Fabushi account while keeping saved accounts intact",
                )
                .to_string(),
            ),
            cx,
        );
    }

    /// Switches seamlessly to another saved account on the active server while preserving
    /// both accounts' isolated disk stores and wiping all transient in-memory UI state.
    pub fn switch_to_saved_account(&mut self, target_user_id: u64, cx: &mut Context<Self>) {
        if Some(target_user_id) == self.session_sync.user_id {
            return;
        }
        let srv_url = self.client.config.server_url.clone();
        let Some(entry) = self
            .storage_layout()
            .find_saved_account(&srv_url, target_user_id)
        else {
            self.begin_add_account(cx);
            return;
        };
        let auth = AuthResponse {
            token: entry.token,
            session_id: entry.session_id,
            user_id: entry.user_id,
            username: entry.username,
            first_name: (!entry.display_name.trim().is_empty()).then_some(entry.display_name),
            created_at: None,
            expires_at: None,
        };
        self.apply_authenticated_session(auth, cx);
    }

    /// Clears session credentials, tears down calls/overlays/Mini Apps, resets views into
    /// clean Guest Mode (without trapping on a login wall), and revokes the remote session token.
    pub fn logout(&mut self, cx: &mut Context<Self>) {
        let pre_logout_browser_sync = self.prepare_pre_logout_browser_sync_job(cx);
        let token = self.session_sync.session_token.clone();
        let session_id = self.session_sync.session_id.clone();
        let active_scope = self.active_account_scope.clone().or_else(|| {
            self.session_sync
                .user_id
                .filter(|&uid| uid > 0)
                .map(|uid| AccountScopeKey::new(&self.client.config.server_url, uid))
        });
        let client = self.client.clone();

        self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
        self.close_point_overlays(cx);
        self.close_point_popover_window_only(cx);
        self.point_and_chat.clear_turn_tracking();
        self.point_and_chat.active_chat_id = None;
        self.point_and_chat.machine.reset();
        self.teardown_active_account_state(true, cx);
        self.clear_stored_session_for_shell(active_scope.as_ref());

        if self.persist_account_stores {
            let cfg = self.client.config.clone();
            let fresh_client = Arc::new(TelegramClient::new(cfg));
            fresh_client
                .ws_transport
                .set_max_reconnect_attempts(fresh_client.config.max_reconnect_attempts);
            self.client = fresh_client;
            self.session_sync.ws_stream_started = false;
            if let Some(ref handler) = self.remote_host.ipc_handler {
                handler.set_client(self.client.clone());
                handler.set_local_node_id(None);
            }
            self.spawn_ws_status_observer(cx);
            let global_dir = self.storage_layout().ensure_global_dir();
            self.reload_preferences_from_dir(&global_dir, false, cx);
        }

        let reset_client = self.client.clone();
        self.auth_wizard.update(cx, |w, wcx| {
            w.reset_after_logout(reset_client);
            w.on_modal_closed(wcx);
        });
        self.overlays.login_modal_open = false;
        self.overlays.login_modal_title = None;
        self.overlays.login_modal_subtitle = None;
        self.sync_settings_advanced_to_active_proxy(cx);
        self.sync_auth_chrome_state(cx);
        if self.persist_account_stores {
            let global_dir = self.preferences_dir.clone();
            self.restore_workspace_tab_session_from_dir(&global_dir, cx);
        } else {
            self.tab_session.suppress_persist = false;
        }

        if let (Some(token), Some(session_id)) = (token, session_id) {
            let http = client.http_client.clone();
            client.runtime().spawn(async move {
                if let Some(sync_job) = pre_logout_browser_sync {
                    sync_job.run_bounded().await;
                }
                let _ = http.revoke_session(&token, &session_id).await;
            });
        } else if let Some(sync_job) = pre_logout_browser_sync {
            client.runtime().spawn(async move {
                sync_job.run_bounded().await;
            });
        }
        cx.notify();
    }

    /// Synchronizes `self.is_authenticated` across all chrome, sidebar, stage, settings, and community views.
    pub(crate) fn sync_auth_chrome_state(&mut self, cx: &mut Context<Self>) {
        let authed = self.is_authenticated;
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_authenticated(authed, scx);
        });
        self.main_menu_drawer.update(cx, |m, mcx| {
            m.set_authenticated(authed, mcx);
        });
        self.settings_router.update(cx, |sr, scx| {
            sr.set_authenticated(authed, scx);
        });
        self.sidebar.update(cx, |sb, scx| {
            sb.set_authenticated(authed, scx);
        });
        self.stage.update(cx, |st, stcx| {
            st.set_authenticated(authed, stcx);
        });
        if let Some(ref cw) = self.community_workspace {
            cw.update(cx, |w, wcx| {
                w.set_host_authenticated(authed);
                wcx.notify();
            });
        }
    }

    /// Opens the floating dismissible `AuthWizardView` login modal over the live workspace.
    pub fn open_login_modal(
        &mut self,
        title: Option<String>,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.is_passcode_locked {
            return;
        }
        self.occlude_browser_for_overlay(cx);
        self.hide_native_full_view_bot_dock_overlay();
        self.blur_composer_and_cancel_ime(cx);
        self.blur_community_if_focused(cx);
        self.clear_all_ime_preedits(cx);
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.close_popovers() {
                scx.notify();
            }
        });
        self.main_menu_drawer.update(cx, |m, mcx| {
            if m.is_open {
                m.close();
                mcx.notify();
            }
        });
        self.sidebar.update(cx, |sb, scx| {
            let changed = sb.is_account_popover_open || sb.search_focused;
            sb.is_account_popover_open = false;
            sb.search_focused = false;
            if changed {
                scx.notify();
            }
        });
        self.overlays.login_modal_open = true;
        self.overlays.login_modal_title = title.clone();
        self.overlays.login_modal_subtitle = subtitle.clone();
        self.auth_wizard.update(cx, |w, wcx| {
            w.prepare_for_modal_open(title, subtitle, wcx);
        });
        cx.notify();
    }

    /// Dismisses the floating `AuthWizardView` login modal, cancelling active QR polling and clearing IME preedit.
    pub fn close_login_modal(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.login_modal_open {
            return;
        }
        self.overlays.login_modal_open = false;
        self.overlays.login_modal_title = None;
        self.overlays.login_modal_subtitle = None;
        self.auth_wizard.update(cx, |w, wcx| {
            w.on_modal_closed(wcx);
        });
        self.clear_all_ime_preedits(cx);
        if !self.is_authenticated && self.tab_session.suppress_persist {
            if self.persist_account_stores {
                let global_dir = self.preferences_dir.clone();
                self.restore_workspace_tab_session_from_dir(&global_dir, cx);
            } else {
                self.tab_session.suppress_persist = false;
            }
        }
        cx.notify();
    }

    /// Returns `true` when authenticated; otherwise opens the floating login modal with a contextual
    /// localized prompt and returns `false`.
    pub fn require_auth_or_prompt_login(
        &mut self,
        zh_title: &str,
        en_title: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_authenticated {
            return true;
        }
        let lang = self.active_lang_id();
        self.open_login_modal(
            Some(tr_str(lang, zh_title, en_title).to_string()),
            Some(
                tr_str(
                    lang,
                    "登录 Fabushi 后即可继续操作",
                    "Sign in to Fabushi to continue",
                )
                .to_string(),
            ),
            cx,
        );
        false
    }

    /// Returns `"zh-CN"` if Chinese locale is active, otherwise `"en"`.
    pub fn active_lang_id(&self) -> &'static str {
        if self.theme_state.is_chinese_locale
            || self
                .preferences
                .localization
                .language_code
                .starts_with("zh")
        {
            "zh-CN"
        } else {
            "en"
        }
    }

    pub fn nav_rail(&self) -> &Entity<NavRail> {
        &self.nav_rail
    }
    pub fn sidebar(&self) -> &Entity<ChatSidebar> {
        &self.sidebar
    }
    pub fn stage(&self) -> &Entity<ConversationStage> {
        &self.stage
    }
    pub fn composer(&self) -> &Entity<CanonicalComposer> {
        &self.composer
    }
    pub fn inspector(&self) -> &Entity<ContextInspector> {
        &self.inspector
    }

    fn attach_overlay_close_observer<V: 'static>(
        &self,
        overlay: &Entity<V>,
        is_closed: impl Fn(&V) -> bool + 'static,
        on_close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.observe(overlay, move |shell: &mut AppShell, ov: Entity<V>, cx| {
            if is_closed(ov.read(cx)) {
                on_close(shell, cx);
                cx.notify();
            }
        })
        .detach();
    }

    pub(crate) fn nav_destination_for_active_panel(&self, cx: &App) -> NavDestination {
        match self.active_panel {
            ActiveWorkspacePanel::Chats | ActiveWorkspacePanel::ContentHub(_) => {
                NavDestination::Chats
            }
            ActiveWorkspacePanel::Calls => NavDestination::Calls,
            ActiveWorkspacePanel::TaskCenter => NavDestination::TaskCenter,
            ActiveWorkspacePanel::McpTools => NavDestination::McpTools,
            ActiveWorkspacePanel::Browser => NavDestination::Browser,
            ActiveWorkspacePanel::Community | ActiveWorkspacePanel::Scenes => {
                NavDestination::Community
            }
            ActiveWorkspacePanel::OrcaBots => NavDestination::OrcaBots,
            ActiveWorkspacePanel::OrcaIde => NavDestination::OrcaIde,
            ActiveWorkspacePanel::OpenBot => NavDestination::OpenBot,
            ActiveWorkspacePanel::RemoteComputers => NavDestination::RemoteComputer,
            ActiveWorkspacePanel::Settings => {
                let sr = self.settings_router.read(cx);
                if sr.standalone_computers_mode
                    && sr.settings_section == SettingsSectionType::Computers
                {
                    NavDestination::RemoteComputer
                } else {
                    NavDestination::Settings
                }
            }
        }
    }

    pub(crate) fn reset_nav_destination_if(
        &mut self,
        matching: &[NavDestination],
        cx: &mut Context<Self>,
    ) {
        let restored = self.nav_destination_for_active_panel(cx);
        let (did_reset, nav_trigger) = self.nav_rail.update(cx, |r, rcx| {
            if matching.contains(&r.active_destination) {
                r.set_active_destination(restored);
                rcx.notify();
                (true, r.trigger_counter)
            } else {
                (false, r.trigger_counter)
            }
        });
        if did_reset {
            self.last_handled_nav_dest = Some(restored);
            self.last_handled_nav_trigger = nav_trigger;
        }
    }

    pub fn show_talk_mode(&mut self, cx: &mut Context<Self>) {
        self.occlude_browser_for_overlay(cx);
        self.prepare_for_media_or_call_overlay_open(cx);
        let peer = self.stage.read(cx).chat_title.clone();
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let overlay = cx.new(|_| {
            let mut o = CallOverlay::new_live(peer, None, None, pal, &lang);
            o.refresh_audio_output_devices();
            o
        });
        self.bind_talk_overlay_observer(&overlay, cx);
        self.rtc_talk.talk_mode_overlay = Some(overlay);
        self.reconcile_chat_scoped_toasts(cx);
    }

    pub fn hide_talk_mode(&mut self, cx: &mut Context<Self>) {
        self.rtc_talk.talk_mode_overlay = None;
        self.clear_ime_if_below_z5_unoccluded(cx);
        self.reset_nav_destination_if(&[NavDestination::TalkMode, NavDestination::Calls], cx);
    }

    pub fn show_remote_computer(&mut self, cx: &mut Context<Self>) {
        self.open_remote_computers_hub(cx);
    }

    pub fn hide_remote_computer(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.is_passcode_locked {
            self.clear_all_ime_preedits(cx);
        }
        self.on_remote_workbench_closing(cx);
        self.overlays.computer_overlay = None;
        let hub_open = self.active_panel == ActiveWorkspacePanel::RemoteComputers
            || (self.active_panel == ActiveWorkspacePanel::Settings
                && self.settings_router.read(cx).settings_section == SettingsSectionType::Computers
                && self.settings_router.read(cx).standalone_computers_mode);
        if !hub_open {
            self.reset_nav_destination_if(&[NavDestination::RemoteComputer], cx);
        }
        self.sync_computers_visibility_and_tailnet_demand(cx);
    }

    pub fn show_media_viewer(
        &mut self,
        url: impl Into<String>,
        is_video: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_media_viewer_with_no_forwards(url.into(), is_video, false, cx);
    }

    pub(crate) fn show_media_viewer_with_no_forwards(
        &mut self,
        url: String,
        is_video: bool,
        no_forwards: bool,
        cx: &mut Context<Self>,
    ) {
        if self.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
            return;
        }
        let lang = self.active_lang_id();
        crate::views::app_shell::shell_stage_actions::attach_media_viewer_overlay(
            self,
            MediaViewer::new(url, is_video).with_no_forwards(no_forwards),
            lang,
            cx,
        );
    }

    pub fn hide_media_viewer(&mut self) {
        self.ime.clear_ime_state();
        self.overlays.media_viewer_overlay = None;
    }

    pub(crate) fn close_media_viewer(&mut self, cx: &mut Context<Self>) {
        self.overlays.media_viewer_overlay = None;
        self.clear_ime_if_below_z5_unoccluded(cx);
    }

    /// Returns the active section currently displayed inside `SettingsRouter`.
    pub fn current_settings_section(&self, cx: &App) -> SettingsSectionType {
        self.settings_router.read(cx).settings_section
    }

    /// Opens or navigates within the lazy `SettingsRouter` modal and dismisses conflicting popovers.
    pub fn navigate_settings_to(&mut self, target: SettingsSectionType, cx: &mut Context<Self>) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        let was_outside = self.active_panel != ActiveWorkspacePanel::Settings;
        self.active_panel = ActiveWorkspacePanel::Settings;
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.cancel_compose_mode();
            sb.is_account_popover_open = false;
            sb_cx.notify();
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        self.stage.update(cx, |st, st_cx| {
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
            st_cx.notify();
        });

        self.settings_router
            .update(cx, |r, rcx| r.navigate_to(target, was_outside, rcx));
        self.sync_nav_rail_destination_silent(NavDestination::Settings, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sync_computers_visibility_and_tailnet_demand(cx);
        self.reconcile_chat_scoped_toasts(cx);
        if was_outside {
            self.refresh_settings_truth(cx);
        }
        cx.notify();
    }

    /// Navigates back one step inside `SettingsRouter`, closing Settings when already at root.
    pub fn navigate_settings_back(&mut self, cx: &mut Context<Self>) {
        if self.is_settings_unoccluded(cx) {
            self.clear_all_ime_preedits(cx);
        } else {
            self.settings_router
                .update(cx, |sr, scx| sr.clear_all_preedits(scx));
        }
        if !self
            .settings_router
            .update(cx, |r, rcx| r.navigate_back(rcx))
        {
            self.close_settings(cx);
        } else {
            self.sync_computers_visibility_and_tailnet_demand(cx);
            cx.notify();
        }
    }

    /// Closes the Settings modal, restores `ActiveWorkspacePanel::Chats`, and resets `SettingsRouter`.
    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.is_settings_unoccluded(cx) {
            self.clear_all_ime_preedits(cx);
        } else {
            self.settings_router
                .update(cx, |sr, scx| sr.clear_all_preedits(scx));
        }
        self.stop_settings_mic_test_capture(cx);
        let was_in_settings = self.active_panel == ActiveWorkspacePanel::Settings;
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.last_handled_nav_dest = Some(NavDestination::Chats);
        let nav_trigger = self.nav_rail.update(cx, |r, rcx| {
            if r.active_destination != NavDestination::Chats {
                r.set_active_destination(NavDestination::Chats);
                rcx.notify();
            }
            r.trigger_counter
        });
        self.last_handled_nav_trigger = nav_trigger;
        self.sync_apple_sidebar_to_active_panel(cx);
        let needs_router_close = {
            let r = self.settings_router.read(cx);
            r.is_open
                || r.settings_section != SettingsSectionType::Main
                || !r.settings_stack.is_empty()
        };
        if needs_router_close {
            self.settings_router
                .update(cx, |r, rcx| r.close_silent(rcx));
        }
        self.sync_computers_visibility_and_tailnet_demand(cx);
        if was_in_settings {
            self.persist_workspace_tab_session_now(cx);
        }
        if was_in_settings || needs_router_close {
            cx.notify();
        }
    }

    /// Returns the coordinated local agent workspace directory scoped under `FabushiLocalHarness`.
    pub fn openbot_data_dir(&self) -> PathBuf {
        self.fabushi_harness
            .as_ref()
            .filter(|h| h.storage_root() == self.preferences_dir.as_path())
            .map(|h| h.agent_workspace_dir())
            .unwrap_or_else(|| {
                FabushiLocalHarness::resolve_agent_workspace_dir(&self.preferences_dir)
            })
    }

    /// Lazily constructs and hydrates the mounted [`OpenBotWorkspaceShell`] GPUI entity,
    /// synchronizing dark/light `OpenBotColorScheme`, locale, and any live `openbot.db` data.
    pub fn ensure_openbot_workspace(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<OpenBotWorkspaceShell> {
        let harness_wf_service = self.ensure_fabushi_harness().workflow_service();
        let tokio_handle = self.client.runtime().handle().clone();
        let shared_runtime = self.ensure_native_openbot_runtime();
        let installed_plugins = self.installed_plugin_picker_items();
        if let Some(existing) = self.openbot_workspace.clone() {
            existing.update(cx, |ws, _| {
                ws.sync_installed_plugins(installed_plugins);
                if let Some(rt) = shared_runtime {
                    ws.set_workflow_runtime(rt);
                } else {
                    ws.set_workflow_service(harness_wf_service, tokio_handle);
                }
            });
            return existing;
        }
        let data_dir = self.openbot_data_dir();
        let scheme = if self.theme_state.palette.mode.is_dark() {
            OpenBotColorScheme::Dark
        } else {
            OpenBotColorScheme::Light
        };
        let lang = self.active_lang_id().to_string();
        let width_px = self.overlays.last_viewport_width.round().max(960.0) as u32;
        let cached_wallet = self
            .settings_router
            .read(cx)
            .settings_billing
            .as_ref()
            .and_then(|sb_ent| {
                let sb = sb_ent.read(cx);
                sb.summary.as_ref().map(|_| {
                    let ledger: Vec<CreditLedgerEntry> = sb
                        .invoices
                        .iter()
                        .map(|inv| CreditLedgerEntry {
                            id: inv.invoice_id.clone(),
                            label: format!("{} ({})", inv.entry_kind, inv.rail),
                            delta_credits: inv.total_micros / 10_000,
                            created_at: inv.status.clone(),
                        })
                        .collect();
                    (sb.credit_balance_micros.max(0) / 10_000, 0.0, ledger)
                })
            })
            .or_else(|| {
                self.settings_router
                    .read(cx)
                    .settings_credits
                    .as_ref()
                    .map(|sc_ent| {
                        let sc = sc_ent.read(cx);
                        let ledger: Vec<CreditLedgerEntry> = sc
                            .transactions
                            .iter()
                            .map(|t| CreditLedgerEntry {
                                id: t.id.clone(),
                                label: t.title.clone(),
                                delta_credits: t.amount,
                                created_at: t.date.clone(),
                            })
                            .collect();
                        (sc.balance_stars as i64, sc.ton_balance, ledger)
                    })
            });
        let cached_usage_rings = self.apple_sidebar.read(cx).usage_ring_metrics.clone();
        let created = cx.new(|_| {
            let mut ws = OpenBotWorkspaceShell::with_data_dir(&data_dir);
            ws.set_embedded_in_app_shell(true);
            ws.sync_color_scheme(scheme);
            ws.sync_locale(&lang);
            ws.set_window_width(width_px);
            if !cached_usage_rings.is_empty() {
                ws.usage_rings = cached_usage_rings;
            }
            ws.sync_installed_plugins(installed_plugins);
            ws.set_workflow_service(harness_wf_service, tokio_handle);
            if let Some(rt) = shared_runtime {
                ws.set_workflow_runtime(rt);
            }
            ws.hydrate_workflows_live();
            if let Some((stars, ton, ledger)) = cached_wallet {
                ws.sync_wallet_credits(stars, ton, 0, ledger);
            }
            ws
        });
        cx.subscribe(
            &created,
            |this, _, event: &OpenBotWorkspaceEvent, cx| match event {
                OpenBotWorkspaceEvent::UsageAction(
                    UsageAndCreditsUiAction::SelectRangeDays(_)
                    | UsageAndCreditsUiAction::Refresh
                    | UsageAndCreditsUiAction::SelectAgentFilter(_),
                ) => {
                    this.refresh_openbot_usage_and_credits(cx);
                }
                OpenBotWorkspaceEvent::UsageAction(UsageAndCreditsUiAction::OpenStorage) => {
                    this.sync_apple_sidebar_to_active_panel(cx);
                    cx.notify();
                }
                OpenBotWorkspaceEvent::UsageAction(
                    UsageAndCreditsUiAction::BuyCredits | UsageAndCreditsUiAction::MoveCredits,
                ) => {
                    this.open_billing_center(BillingCenterTab::CreditsAndInvoices, cx);
                    this.refresh_wallet(cx);
                }
                OpenBotWorkspaceEvent::OpenProvidersSettings => {
                    this.navigate_settings_to(SettingsSectionType::AiProviders, cx);
                }
                OpenBotWorkspaceEvent::OpenConnectProviderModal {
                    initial_provider_id,
                } => {
                    this.open_connect_provider_modal(initial_provider_id.clone(), cx);
                }
                OpenBotWorkspaceEvent::OpenBillingSettings => {
                    this.open_billing_center(BillingCenterTab::Plans, cx);
                }
                OpenBotWorkspaceEvent::OpenSettingsRouter => {
                    this.navigate_settings_to(SettingsSectionType::Main, cx);
                }
                OpenBotWorkspaceEvent::OpenPluginApp { app_id } => {
                    let _ = this.launch_installed_fapp_offline(app_id, cx);
                }
                OpenBotWorkspaceEvent::ImportPluginArchive => {
                    this.pick_and_inspect_plugin_archive(cx);
                }
                OpenBotWorkspaceEvent::DistillAutomationToPluginZip { workflow_id } => {
                    this.package_and_install_automation_plugin(workflow_id.clone(), cx);
                }
                OpenBotWorkspaceEvent::ExportAutomationPluginZip { workflow_id } => {
                    this.export_automation_plugin_zip(workflow_id.clone(), cx);
                }
                OpenBotWorkspaceEvent::AutomationsChanged => {
                    this.ensure_workflow_event_sink_and_scheduler(cx);
                    this.sync_local_workflows_to_tasks_workspace(cx);
                }
                OpenBotWorkspaceEvent::ShowToast {
                    message,
                    duration_ms,
                } => {
                    this.show_non_chat_toast(message.clone(), *duration_ms, cx);
                }
                _ => {}
            },
        )
        .detach();
        self.openbot_workspace = Some(created.clone());
        created
    }

    /// Queries real upstream rate-limit windows (`chatgpt.com/backend-api/wham/usage`,
    /// `api.anthropic.com/api/oauth/usage`, `api.kimi.com/coding/v1/usages`) for all locally
    /// connected accounts and updates left-sidebar rings (`AppleAppSidebar`) + `OpenBotWorkspaceShell`.
    /// Never fabricates placeholder rings or substitutes context/cache ratios.
    pub fn refresh_live_provider_usage_rings(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            return;
        }
        let items = self.magpie_local.discovered_items.clone();
        let active_pid = self
            .magpie_local
            .active_local_provider_id
            .clone()
            .or_else(|| {
                self.magpie_local
                    .provider_prefs
                    .active_subscription_id
                    .clone()
            });
        let home = crate::views::app_shell::local_subscription_bridge::resolve_local_home_dir();
        let runtime = self.client.runtime().clone();
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let rings = runtime
                .spawn(async move {
                    crate::views::app_shell::provider_usage_poller::poll_live_provider_usage_rings(
                        &items,
                        home.as_deref(),
                        active_pid.as_deref(),
                    )
                    .await
                })
                .await
                .unwrap_or_default();
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.apple_sidebar.update(cx, |sb, scx| {
                    sb.set_usage_ring_metrics(rings.clone());
                    scx.notify();
                });
                if let Some(ref ws) = shell.openbot_workspace {
                    ws.update(cx, |w, wcx| {
                        w.usage_rings = rings;
                        wcx.notify();
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs a deduplicated 5-second background polling loop refreshing real host OS CPU, memory,
    /// and disk utilization while the OpenBot `Usage` page is visible (matching OpenBot `UsageMachine.tsx`).
    fn start_usage_machine_metrics_poller(&mut self, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static MACHINE_POLL_GEN: AtomicU64 = AtomicU64::new(0);
        let poll_gen = MACHINE_POLL_GEN
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let pref_dir = self.preferences_dir.clone();
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_secs(5))
                    .await;
                if MACHINE_POLL_GEN.load(Ordering::SeqCst) != poll_gen {
                    return;
                }
                let still_on_usage = weak
                    .update(app, |shell, cx| {
                        shell.active_panel == ActiveWorkspacePanel::OpenBot
                            && shell.openbot_workspace.as_ref().is_some_and(|ws| {
                                ws.read(cx).active_page == crate::views::openbot::OpenBotPage::Usage
                            })
                    })
                    .unwrap_or(false);
                if !still_on_usage {
                    return;
                }
                let dir_clone = pref_dir.clone();
                let Ok(machine) = runtime
                    .spawn_blocking(move || {
                        crate::views::openbot::machine_metrics::sample_host_machine_metrics(
                            &dir_clone,
                        )
                    })
                    .await
                else {
                    return;
                };
                if MACHINE_POLL_GEN.load(Ordering::SeqCst) != poll_gen {
                    return;
                }
                let ok = weak
                    .update(app, |shell, cx| {
                        if let Some(ref ws) = shell.openbot_workspace {
                            ws.update(cx, |w, wcx| {
                                w.usage_credits.apply_machine_metrics(machine);
                                w.library_panel.resources = machine;
                                wcx.notify();
                            });
                        }
                    })
                    .is_ok();
                if !ok {
                    return;
                }
            }
        })
        .detach();
    }

    /// Aggregates real local desktop AI telemetry across ALL active `FabushiBotHost` per-bot
    /// engines AND all on-disk `<fabushi_dir>/*/hermes_state.db` stores. Excludes synthetic
    /// offline rule-bot (`local_hermes` / `hermes-local-v1`) entries, counts real user/assistant
    /// messages, and buckets into local OS calendar dates so the Usage page reflects real spend.
    fn collect_local_fabushi_usage_dto(
        host: Option<&gpui_telegram_agent::fabushi_bot::FabushiBotHost>,
        fabushi_dir: Option<&std::path::Path>,
        known_bot_names: &std::collections::HashMap<String, String>,
        range_days: u32,
        agent_filter: Option<&str>,
    ) -> Option<gpui_telegram_client::net::HermesUsageSummaryDto> {
        use chrono::{Duration as ChronoDuration, Local, TimeZone, Utc};
        use gpui_telegram_agent::hermes::HermesEngine;
        use gpui_telegram_agent::hermes::providers::{
            ApiMode, TokenUsage, estimate_token_cost_usd, is_synthetic_local_rule_usage,
        };
        use gpui_telegram_agent::hermes::state_db::{
            HermesStateStore, SessionListFilter, UsageEventRecord,
        };
        use gpui_telegram_client::net::{
            HermesAgentUsageDto, HermesDailyUsageDto, HermesProviderUsageDto, HermesUsageSummaryDto,
        };
        use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
        use std::path::PathBuf;
        use std::sync::Arc;

        let clamped = range_days.clamp(1, 365);
        let since_ms =
            (Utc::now() - ChronoDuration::days(i64::from(clamped) + 1)).timestamp_millis();
        let filter_trimmed = agent_filter.map(str::trim).filter(|s| !s.is_empty());

        let mut bot_name_map: HashMap<String, String> = known_bot_names.clone();
        let mut seen_db_paths: HashSet<PathBuf> = HashSet::new();

        enum StoreHandle {
            Engine(Arc<HermesEngine>),
            Owned(HermesStateStore),
        }
        impl StoreHandle {
            fn store(&self) -> &HermesStateStore {
                match self {
                    Self::Engine(e) => e.store(),
                    Self::Owned(s) => s,
                }
            }
        }
        struct StoreTarget {
            handle: StoreHandle,
            fallback_agent_key: String,
            alt_agent_keys: Vec<String>,
            fallback_name: Option<String>,
        }
        let mut stores: Vec<StoreTarget> = Vec::new();
        let mut seen_store_ptrs: HashSet<usize> = HashSet::new();

        // 1. Collect all active in-process bot instances & engines from FabushiBotHost
        if let Some(h) = host {
            for inst in h.list_instances() {
                let profile_name = inst.profile().name.trim().to_string();
                let uid_str = inst.bot_user_id.to_string();
                if !profile_name.is_empty() {
                    bot_name_map
                        .entry(uid_str.clone())
                        .or_insert_with(|| profile_name.clone());
                    if !inst.agent_id.trim().is_empty() {
                        bot_name_map
                            .entry(inst.agent_id.trim().to_string())
                            .or_insert_with(|| profile_name.clone());
                    }
                }
                let db_path = inst.agent_dir.join("hermes_state.db");
                if let Ok(canon) = std::fs::canonicalize(&db_path) {
                    seen_db_paths.insert(canon);
                } else {
                    seen_db_paths.insert(db_path);
                }
                let eng = inst.engine();
                let ptr = Arc::as_ptr(&eng) as usize;
                if seen_store_ptrs.insert(ptr) {
                    let mut alts = vec![uid_str.clone()];
                    if !inst.agent_id.trim().is_empty() {
                        alts.push(inst.agent_id.trim().to_string());
                    }
                    stores.push(StoreTarget {
                        handle: StoreHandle::Engine(eng),
                        fallback_agent_key: uid_str,
                        alt_agent_keys: alts,
                        fallback_name: (!profile_name.is_empty()).then_some(profile_name),
                    });
                }
            }
            for (bot_uid, engine) in h.all_engines() {
                let ptr = Arc::as_ptr(&engine) as usize;
                if seen_store_ptrs.insert(ptr) {
                    let key = bot_uid
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| "default".to_string());
                    let fallback_name = bot_name_map.get(&key).cloned();
                    stores.push(StoreTarget {
                        handle: StoreHandle::Engine(engine),
                        fallback_agent_key: key.clone(),
                        alt_agent_keys: vec![key],
                        fallback_name,
                    });
                }
            }
        }

        // 2. Also scan all on-disk <fabushi_dir>/hermes_state.db and <fabushi_dir>/*/hermes_state.db
        //    so usage from previously active or unbooted local bots is never missed.
        if let Some(root_dir) = fabushi_dir {
            let mut candidate_dirs: Vec<(PathBuf, Option<String>)> =
                vec![(root_dir.to_path_buf(), None)];
            if let Ok(entries) = std::fs::read_dir(root_dir) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        let dir_name = ent.file_name().to_string_lossy().to_string();
                        if dir_name == "agents" {
                            if let Ok(sub) = std::fs::read_dir(&p) {
                                for sub_ent in sub.flatten() {
                                    let sp = sub_ent.path();
                                    if sp.is_dir() {
                                        let slug =
                                            sub_ent.file_name().to_string_lossy().to_string();
                                        candidate_dirs.push((sp, Some(slug)));
                                    }
                                }
                            }
                        } else {
                            candidate_dirs.push((p, Some(dir_name)));
                        }
                    }
                }
            }

            for (dir, dir_slug) in candidate_dirs {
                // Harvest display name & bot_user_id from profile.json / settings.json when present
                let mut disk_name: Option<String> = None;
                let mut disk_uid: Option<String> = None;
                if let Ok(raw) = std::fs::read_to_string(dir.join("profile.json")) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(n) = val
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            disk_name = Some(n.to_string());
                        }
                    }
                }
                if let Ok(raw) = std::fs::read_to_string(dir.join("settings.json")) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(uid) = val.get("bot_user_id").and_then(|v| v.as_i64()) {
                            disk_uid = Some(uid.to_string());
                        }
                    }
                }
                if let Some(ref name) = disk_name {
                    if let Some(ref uid) = disk_uid {
                        bot_name_map
                            .entry(uid.clone())
                            .or_insert_with(|| name.clone());
                    }
                    if let Some(ref slug) = dir_slug {
                        bot_name_map
                            .entry(slug.clone())
                            .or_insert_with(|| name.clone());
                    }
                }

                let db_path = dir.join("hermes_state.db");
                if !db_path.is_file() {
                    continue;
                }
                let canon = std::fs::canonicalize(&db_path).unwrap_or(db_path.clone());
                if !seen_db_paths.insert(canon) {
                    continue;
                }
                if let Ok(store) = HermesStateStore::open(&db_path) {
                    let fallback_key = disk_uid
                        .clone()
                        .or_else(|| dir_slug.clone())
                        .unwrap_or_else(|| "default".to_string());
                    let mut alts = vec![fallback_key.clone()];
                    if let Some(slug) = dir_slug {
                        if !alts.contains(&slug) {
                            alts.push(slug);
                        }
                    }
                    let fallback_name =
                        disk_name.or_else(|| bot_name_map.get(&fallback_key).cloned());
                    stores.push(StoreTarget {
                        handle: StoreHandle::Owned(store),
                        fallback_agent_key: fallback_key,
                        alt_agent_keys: alts,
                        fallback_name,
                    });
                }
            }
        }

        if stores.is_empty() {
            return None;
        }

        let dates = UsageAndCreditsState::local_date_window(clamped);
        let date_index: HashMap<&str, usize> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| (d.as_str(), i))
            .collect();

        struct PAcc {
            display_name: String,
            input: u64,
            output: u64,
            cached: u64,
            cache_cr: u64,
            cost: f64,
            turns: u64,
            models: BTreeSet<String>,
            daily_cost: Vec<f64>,
            daily_tokens: Vec<u64>,
            daily_cached: Vec<u64>,
        }
        struct MAcc {
            provider: String,
            input: u64,
            output: u64,
            cached: u64,
            cache_cr: u64,
            cost: f64,
            turns: u64,
        }
        struct AAcc {
            name: String,
            provider_scores: BTreeMap<String, (f64, u64)>,
            sessions: BTreeSet<String>,
            input: u64,
            output: u64,
            cached: u64,
            cache_cr: u64,
            cost: f64,
            turns: u64,
        }
        struct DAcc {
            input: u64,
            output: u64,
            cached: u64,
            cache_cr: u64,
            cost: f64,
            turns: u64,
        }

        let mut by_provider: BTreeMap<String, PAcc> = BTreeMap::new();
        let mut by_model: BTreeMap<(String, String), MAcc> = BTreeMap::new();
        let mut by_agent: BTreeMap<String, AAcc> = BTreeMap::new();
        let mut by_day: BTreeMap<String, DAcc> = BTreeMap::new();
        let mut sessions: BTreeSet<String> = BTreeSet::new();
        let mut seen_event_ids: HashSet<String> = HashSet::new();
        let mut seen_legacy_sessions: HashSet<String> = HashSet::new();

        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut cached_tokens = 0u64;
        let mut cache_creation_tokens = 0u64;
        let mut total_cost = 0.0f64;
        let mut total_turns = 0u64;
        let mut total_user_msgs = 0u64;
        let mut total_assistant_msgs = 0u64;
        let mut earliest_ms: Option<i64> = None;

        let infer_api_mode = |provider_id: &str, model: &str| -> ApiMode {
            let p = provider_id.trim().to_ascii_lowercase();
            let m = model.trim().to_ascii_lowercase();
            if p.contains("anthropic") || p.contains("claude") || m.contains("claude") {
                ApiMode::AnthropicMessages
            } else {
                ApiMode::ChatCompletions
            }
        };

        let resolve_agent_display =
            |key: &str, fallback_name: Option<&str>, map: &HashMap<String, String>| -> String {
                if let Some(n) = map.get(key) {
                    if !n.trim().is_empty() {
                        return n.trim().to_string();
                    }
                }
                if let Some(n) = fallback_name {
                    if !n.trim().is_empty() {
                        return n.trim().to_string();
                    }
                }
                if key == "default" {
                    "Default Assistant".to_string()
                } else {
                    key.to_string()
                }
            };

        for target in &stores {
            let mut store_matched_sessions: BTreeSet<String> = BTreeSet::new();
            let mut store_event_sessions: HashSet<String> = HashSet::new();

            let events: Vec<UsageEventRecord> = target
                .handle
                .store()
                .list_usage_events(Some(since_ms), None)
                .unwrap_or_default();

            for ev in events {
                if !ev.id.trim().is_empty() && !seen_event_ids.insert(ev.id.clone()) {
                    continue;
                }
                if is_synthetic_local_rule_usage(&ev.provider_id, &ev.model, None) {
                    continue;
                }
                let day_str = Local
                    .timestamp_millis_opt(ev.occurred_at_ms)
                    .single()
                    .or_else(|| {
                        Utc.timestamp_millis_opt(ev.occurred_at_ms)
                            .single()
                            .map(|u| u.with_timezone(&Local))
                    })
                    .map(|dt| dt.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                let Some(&day_idx) = date_index.get(day_str.as_str()) else {
                    continue;
                };
                let agent_key = if !ev.bot_id.trim().is_empty() {
                    ev.bot_id.trim().to_string()
                } else {
                    target.fallback_agent_key.clone()
                };
                if let Some(f) = filter_trimmed {
                    let matches = agent_key == f || target.alt_agent_keys.iter().any(|k| k == f);
                    if !matches {
                        continue;
                    }
                }

                let in_t = ev.input_tokens.max(0) as u64;
                let out_t = ev.output_tokens.max(0) as u64;
                let cache_t = ev.cached_tokens.max(0) as u64;
                let cache_cr = ev.cache_creation_tokens.max(0) as u64;
                if in_t == 0 && out_t == 0 && (!ev.cost_usd.is_finite() || ev.cost_usd <= 0.0) {
                    continue;
                }

                let raw_pid = ev.provider_id.trim();
                let model = ev.model.trim().to_string();
                let (pid, display_name) =
                    crate::views::openbot::secondary_pages::canonicalize_openbot_provider_with_model(
                        raw_pid, &model,
                    );
                let cost = if ev.cost_usd.is_finite() && ev.cost_usd > 0.0 {
                    ev.cost_usd
                } else {
                    let api_mode = infer_api_mode(&pid, &model);
                    let est_in = if api_mode == ApiMode::AnthropicMessages {
                        in_t.saturating_sub(cache_t).saturating_sub(cache_cr)
                    } else {
                        in_t
                    };
                    estimate_token_cost_usd(
                        &pid,
                        &model,
                        api_mode,
                        &TokenUsage {
                            input_tokens: est_in,
                            output_tokens: out_t,
                            cache_read_tokens: cache_t,
                            cache_creation_tokens: cache_cr,
                            total_tokens: in_t.saturating_add(out_t),
                            estimated_cost_usd: 0.0,
                        },
                    )
                };

                prompt_tokens = prompt_tokens.saturating_add(in_t);
                completion_tokens = completion_tokens.saturating_add(out_t);
                cached_tokens = cached_tokens.saturating_add(cache_t);
                cache_creation_tokens = cache_creation_tokens.saturating_add(cache_cr);
                total_cost += cost;
                total_turns = total_turns.saturating_add(1);

                if !ev.session_id.trim().is_empty() {
                    sessions.insert(ev.session_id.clone());
                    store_matched_sessions.insert(ev.session_id.clone());
                    store_event_sessions.insert(ev.session_id.clone());
                }
                if earliest_ms.is_none_or(|prev| ev.occurred_at_ms < prev) {
                    earliest_ms = Some(ev.occurred_at_ms);
                }

                let p_ent = by_provider.entry(pid.clone()).or_insert_with(|| PAcc {
                    display_name: display_name.clone(),
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                    models: BTreeSet::new(),
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                });
                p_ent.input = p_ent.input.saturating_add(in_t);
                p_ent.output = p_ent.output.saturating_add(out_t);
                p_ent.cached = p_ent.cached.saturating_add(cache_t);
                p_ent.cache_cr = p_ent.cache_cr.saturating_add(cache_cr);
                p_ent.cost += cost;
                p_ent.turns = p_ent.turns.saturating_add(1);
                if !model.is_empty() {
                    p_ent.models.insert(model.clone());
                }
                p_ent.daily_cost[day_idx] += cost;
                p_ent.daily_tokens[day_idx] =
                    p_ent.daily_tokens[day_idx].saturating_add(in_t.saturating_add(out_t));
                p_ent.daily_cached[day_idx] = p_ent.daily_cached[day_idx].saturating_add(cache_t);

                let m_ent = by_model
                    .entry((pid.clone(), model.clone()))
                    .or_insert_with(|| MAcc {
                        provider: pid.clone(),
                        input: 0,
                        output: 0,
                        cached: 0,
                        cache_cr: 0,
                        cost: 0.0,
                        turns: 0,
                    });
                m_ent.input = m_ent.input.saturating_add(in_t);
                m_ent.output = m_ent.output.saturating_add(out_t);
                m_ent.cached = m_ent.cached.saturating_add(cache_t);
                m_ent.cache_cr = m_ent.cache_cr.saturating_add(cache_cr);
                m_ent.cost += cost;
                m_ent.turns = m_ent.turns.saturating_add(1);

                let a_name = resolve_agent_display(
                    &agent_key,
                    target.fallback_name.as_deref(),
                    &bot_name_map,
                );
                let a_ent = by_agent.entry(agent_key.clone()).or_insert_with(|| AAcc {
                    name: a_name,
                    provider_scores: BTreeMap::new(),
                    sessions: BTreeSet::new(),
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                });
                if !pid.is_empty() {
                    let sc = a_ent.provider_scores.entry(pid.clone()).or_insert((0.0, 0));
                    sc.0 += cost;
                    sc.1 = sc.1.saturating_add(in_t.saturating_add(out_t));
                }
                if !ev.session_id.trim().is_empty() {
                    a_ent.sessions.insert(ev.session_id.clone());
                }
                a_ent.input = a_ent.input.saturating_add(in_t);
                a_ent.output = a_ent.output.saturating_add(out_t);
                a_ent.cached = a_ent.cached.saturating_add(cache_t);
                a_ent.cache_cr = a_ent.cache_cr.saturating_add(cache_cr);
                a_ent.cost += cost;
                a_ent.turns = a_ent.turns.saturating_add(1);

                let d_ent = by_day.entry(day_str).or_insert_with(|| DAcc {
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                });
                d_ent.input = d_ent.input.saturating_add(in_t);
                d_ent.output = d_ent.output.saturating_add(out_t);
                d_ent.cached = d_ent.cached.saturating_add(cache_t);
                d_ent.cache_cr = d_ent.cache_cr.saturating_add(cache_cr);
                d_ent.cost += cost;
                d_ent.turns = d_ent.turns.saturating_add(1);
            }

            // Rescue real-provider legacy sessions that predate `usage_events` (excluding local rule-bot!)
            let legacy_sessions = target
                .handle
                .store()
                .list_sessions(SessionListFilter {
                    limit: Some(500),
                    ..Default::default()
                })
                .unwrap_or_default();
            for sess in legacy_sessions {
                let ts_ms = sess.ended_at.unwrap_or(sess.started_at);
                if ts_ms < since_ms {
                    continue;
                }
                let day_str = Local
                    .timestamp_millis_opt(ts_ms)
                    .single()
                    .or_else(|| {
                        Utc.timestamp_millis_opt(ts_ms)
                            .single()
                            .map(|u| u.with_timezone(&Local))
                    })
                    .map(|dt| dt.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                let Some(&day_idx) = date_index.get(day_str.as_str()) else {
                    continue;
                };
                if store_event_sessions.contains(&sess.id)
                    || !seen_legacy_sessions.insert(sess.id.clone())
                {
                    continue;
                }
                if is_synthetic_local_rule_usage(&sess.api_mode, &sess.model, None) {
                    continue;
                }
                let in_t = sess.input_tokens.max(0) as u64;
                let out_t = sess.output_tokens.max(0) as u64;
                if in_t == 0 && out_t == 0 {
                    continue;
                }
                let agent_key = sess
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| target.fallback_agent_key.clone());
                if let Some(f) = filter_trimmed {
                    let matches = agent_key == f || target.alt_agent_keys.iter().any(|k| k == f);
                    if !matches {
                        continue;
                    }
                }
                let model = sess.model.trim().to_string();
                let (pid, display_name) =
                    crate::views::openbot::secondary_pages::canonicalize_openbot_provider_with_model(
                        sess.api_mode.trim(),
                        &model,
                    );
                if is_synthetic_local_rule_usage(&pid, &model, None) {
                    continue;
                }
                let cost = if sess.total_cost_usd.is_finite() && sess.total_cost_usd > 0.0 {
                    sess.total_cost_usd
                } else {
                    estimate_token_cost_usd(
                        &pid,
                        &model,
                        infer_api_mode(&pid, &model),
                        &TokenUsage {
                            input_tokens: in_t,
                            output_tokens: out_t,
                            cache_read_tokens: 0,
                            cache_creation_tokens: 0,
                            total_tokens: in_t.saturating_add(out_t),
                            estimated_cost_usd: 0.0,
                        },
                    )
                };
                let turns = (sess.message_count.max(1) as u64 + 1) / 2;
                prompt_tokens = prompt_tokens.saturating_add(in_t);
                completion_tokens = completion_tokens.saturating_add(out_t);
                total_cost += cost;
                total_turns = total_turns.saturating_add(turns);
                sessions.insert(sess.id.clone());
                store_matched_sessions.insert(sess.id.clone());
                if earliest_ms.is_none_or(|prev| ts_ms < prev) {
                    earliest_ms = Some(ts_ms);
                }

                let p_ent = by_provider.entry(pid.clone()).or_insert_with(|| PAcc {
                    display_name: display_name.clone(),
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                    models: BTreeSet::new(),
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                });
                p_ent.input = p_ent.input.saturating_add(in_t);
                p_ent.output = p_ent.output.saturating_add(out_t);
                p_ent.cost += cost;
                p_ent.turns = p_ent.turns.saturating_add(turns);
                if !model.is_empty() {
                    p_ent.models.insert(model.clone());
                }
                p_ent.daily_cost[day_idx] += cost;
                p_ent.daily_tokens[day_idx] =
                    p_ent.daily_tokens[day_idx].saturating_add(in_t.saturating_add(out_t));

                let m_ent = by_model
                    .entry((pid.clone(), model.clone()))
                    .or_insert_with(|| MAcc {
                        provider: pid.clone(),
                        input: 0,
                        output: 0,
                        cached: 0,
                        cache_cr: 0,
                        cost: 0.0,
                        turns: 0,
                    });
                m_ent.input = m_ent.input.saturating_add(in_t);
                m_ent.output = m_ent.output.saturating_add(out_t);
                m_ent.cost += cost;
                m_ent.turns = m_ent.turns.saturating_add(turns);

                let a_name = resolve_agent_display(
                    &agent_key,
                    target.fallback_name.as_deref(),
                    &bot_name_map,
                );
                let a_ent = by_agent.entry(agent_key.clone()).or_insert_with(|| AAcc {
                    name: a_name,
                    provider_scores: BTreeMap::new(),
                    sessions: BTreeSet::new(),
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                });
                if !pid.is_empty() {
                    let sc = a_ent.provider_scores.entry(pid.clone()).or_insert((0.0, 0));
                    sc.0 += cost;
                    sc.1 = sc.1.saturating_add(in_t.saturating_add(out_t));
                }
                a_ent.sessions.insert(sess.id.clone());
                a_ent.input = a_ent.input.saturating_add(in_t);
                a_ent.output = a_ent.output.saturating_add(out_t);
                a_ent.cost += cost;
                a_ent.turns = a_ent.turns.saturating_add(turns);

                let d_ent = by_day.entry(day_str).or_insert_with(|| DAcc {
                    input: 0,
                    output: 0,
                    cached: 0,
                    cache_cr: 0,
                    cost: 0.0,
                    turns: 0,
                });
                d_ent.input = d_ent.input.saturating_add(in_t);
                d_ent.output = d_ent.output.saturating_add(out_t);
                d_ent.cost += cost;
                d_ent.turns = d_ent.turns.saturating_add(turns);
            }

            if !store_matched_sessions.is_empty() {
                let sids: Vec<String> = store_matched_sessions.into_iter().collect();
                if let Ok((u_cnt, a_cnt)) = target
                    .handle
                    .store()
                    .count_messages_by_role_for_sessions(&sids, Some(since_ms))
                {
                    total_user_msgs = total_user_msgs.saturating_add(u_cnt);
                    total_assistant_msgs = total_assistant_msgs.saturating_add(a_cnt);
                }
            }
        }

        if total_turns == 0 && prompt_tokens == 0 && completion_tokens == 0 && total_cost <= 0.0 {
            return None;
        }

        // Fall back to turn counts only when the store had usage_events without message rows.
        let user_messages = if total_user_msgs > 0 {
            total_user_msgs
        } else {
            total_turns
        };
        let assistant_messages = if total_assistant_msgs > 0 {
            total_assistant_msgs
        } else {
            total_turns
        };

        let providers_dto: Vec<HermesProviderUsageDto> = by_provider
            .into_iter()
            .map(|(pid, acc)| HermesProviderUsageDto {
                display_name: acc.display_name,
                provider_id: pid,
                input_tokens: acc.input,
                output_tokens: acc.output,
                cached_tokens: acc.cached,
                cache_creation_tokens: acc.cache_cr,
                total_tokens: acc.input.saturating_add(acc.output),
                cost_usd: acc.cost,
                turns: acc.turns,
                models: acc.models.into_iter().collect(),
                daily_cost_usd: acc.daily_cost,
                daily_tokens: acc.daily_tokens,
                daily_cached_tokens: acc.daily_cached,
            })
            .collect();

        let models_json: Vec<serde_json::Value> = by_model
            .into_iter()
            .map(|((_, model), acc)| {
                serde_json::json!({
                    "provider_id": acc.provider,
                    "model": model,
                    "input_tokens": acc.input,
                    "output_tokens": acc.output,
                    "cached_tokens": acc.cached,
                    "cache_creation_tokens": acc.cache_cr,
                    "total_cost_usd": acc.cost,
                    "message_count": acc.turns,
                })
            })
            .collect();

        let agents_dto: Vec<HermesAgentUsageDto> = by_agent
            .into_iter()
            .map(|(aid, acc)| {
                let dominant_provider = acc
                    .provider_scores
                    .into_iter()
                    .max_by(|(_, (ca, ta)), (_, (cb, tb))| {
                        ca.partial_cmp(cb)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| ta.cmp(tb))
                    })
                    .map(|(pid, _)| pid)
                    .unwrap_or_default();
                HermesAgentUsageDto {
                    agent_id: aid,
                    agent_name: acc.name,
                    provider_id: dominant_provider,
                    sessions: acc.sessions.len().max(1) as u64,
                    input_tokens: acc.input,
                    output_tokens: acc.output,
                    cached_tokens: acc.cached,
                    cache_creation_tokens: acc.cache_cr,
                    cost_usd: acc.cost,
                    turns: acc.turns,
                }
            })
            .collect();

        let daily_dto: Vec<HermesDailyUsageDto> = by_day
            .into_iter()
            .map(|(date, acc)| {
                let uncached_input = acc
                    .input
                    .saturating_sub(acc.cached)
                    .saturating_sub(acc.cache_cr);
                HermesDailyUsageDto {
                    date,
                    uncached_input,
                    cached_input: acc.cached,
                    cache_creation: acc.cache_cr,
                    output: acc.output,
                    processed_tokens: acc.input.saturating_add(acc.output),
                    cost_usd: acc.cost,
                    turns: acc.turns,
                }
            })
            .collect();

        let collection_started_at = earliest_ms
            .and_then(|ms| {
                Local.timestamp_millis_opt(ms).single().or_else(|| {
                    Utc.timestamp_millis_opt(ms)
                        .single()
                        .map(|u| u.with_timezone(&Local))
                })
            })
            .map(|dt| dt.format("%Y-%m-%d").to_string());

        Some(HermesUsageSummaryDto {
            total_turns,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            estimated_cost_usd: total_cost,
            tool_calls: 0,
            by_model: models_json,
            range_days: clamped,
            dates,
            by_provider: providers_dto,
            sessions_count: sessions.len().max(1) as u64,
            user_messages,
            assistant_messages,
            cache_creation_tokens,
            by_agent: agents_dto,
            daily: daily_dto,
            by_skill: Vec::new(),
            collection_started_at,
            updated_at: Some(Local::now().format("%Y/%-m/%-d %H:%M:%S").to_string()),
        })
    }

    /// Fetches real server AI billing telemetry (`GET /api/v1/hermes/usage?days=N`), local in-process
    /// & on-disk `FabushiBotHost` SQLite `usage_events`, local `openbot.db` `AgentUsageStore`
    /// analytics, real host OS CPU/Memory/Disk metrics, wallet Stars/TON balance, and live provider
    /// quota rings.
    pub fn refresh_openbot_usage_and_credits(&mut self, cx: &mut Context<Self>) {
        let (range_days, selected_agent) = self
            .openbot_workspace
            .as_ref()
            .map(|ws| {
                let r = ws.read(cx);
                (
                    r.usage_credits.selected_range_days.clamp(1, 365),
                    r.usage_credits.selected_agent_id.clone(),
                )
            })
            .unwrap_or((30, None));
        let data_dir = self.openbot_data_dir();
        let harness_for_usage = self.fabushi_harness.clone();
        let pref_dir = self.preferences_dir.clone();
        let fabushi_dir = self.session_sync.user_id.map(|uid| {
            harness_for_usage
                .as_ref()
                .filter(|h| h.storage_root() == pref_dir.as_path())
                .map(|h| h.local_fabushi_dir(uid))
                .unwrap_or_else(|| {
                    crate::views::app_shell::shell_bot_browser::user_local_fabushi_dir(
                        &pref_dir, uid,
                    )
                })
        });
        let local_fabushi_opt = self.bot_browser.local_fabushi.clone();

        // Build known assistant directory (`(id, display_name, provider_hint)`) & name map
        let mut known_bot_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut known_agents: Vec<(String, String, String)> = Vec::new();
        let infer_model_provider = |model: &str| -> String {
            let m = model.trim().to_ascii_lowercase();
            if m.contains("claude") {
                "claude".to_string()
            } else if m.contains("gpt-")
                || m.contains("codex")
                || m.starts_with("o3")
                || m.starts_with("o4")
            {
                "codex".to_string()
            } else if m.contains("grok") {
                "grok".to_string()
            } else if m.contains("gemini") {
                "antigravity".to_string()
            } else {
                String::new()
            }
        };
        for bot in &self.miniapps.fabushi_bots {
            let uid_str = bot.bot_user_id.to_string();
            let name = if !bot.display_name.trim().is_empty() {
                bot.display_name.trim().to_string()
            } else if !bot.username.trim().is_empty() {
                bot.username.trim().to_string()
            } else {
                uid_str.clone()
            };
            known_bot_names.insert(uid_str.clone(), name.clone());
            if !bot.agent_id.trim().is_empty() {
                known_bot_names.insert(bot.agent_id.trim().to_string(), name.clone());
            }
            known_agents.push((uid_str, name, infer_model_provider(&bot.preferred_model)));
        }
        if let Some(ref host) = local_fabushi_opt {
            for inst in host.list_instances() {
                let uid_str = inst.bot_user_id.to_string();
                let name = inst.profile().name.trim().to_string();
                let display = if !name.is_empty() {
                    name
                } else {
                    uid_str.clone()
                };
                known_bot_names
                    .entry(uid_str.clone())
                    .or_insert_with(|| display.clone());
                if !inst.agent_id.trim().is_empty() {
                    known_bot_names
                        .entry(inst.agent_id.trim().to_string())
                        .or_insert_with(|| display.clone());
                }
                if !known_agents.iter().any(|(id, _, _)| id == &uid_str) {
                    known_agents.push((
                        uid_str,
                        display,
                        infer_model_provider(&inst.settings().preferred_model),
                    ));
                }
            }
        }
        if let Some(ref ws) = self.openbot_workspace {
            let r = ws.read(cx);
            for a in &r.agents {
                if !a.id.trim().is_empty() && !a.name.trim().is_empty() {
                    known_bot_names
                        .entry(a.id.trim().to_string())
                        .or_insert_with(|| a.name.trim().to_string());
                    if !known_agents.iter().any(|(id, _, _)| id == a.id.trim()) {
                        known_agents.push((
                            a.id.trim().to_string(),
                            a.name.trim().to_string(),
                            String::new(),
                        ));
                    }
                }
            }
        }

        // Also kick off real upstream rate-limit polling for the left-sidebar rings
        // and start/refresh the 5-second live host CPU/RAM/Disk meter poller (1:1 OpenBot UsageMachine).
        self.refresh_live_provider_usage_rings(cx);
        self.start_usage_machine_metrics_poller(cx);

        let Some(fence) = self.capture_client_fence() else {
            let runtime = self.client.runtime().clone();
            let agent_for_local = selected_agent.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let (local_analytics, local_fab_dto, machine, storage) = runtime
                    .spawn_blocking(move || {
                        let ob = load_openbot_host_analytics_scoped(
                            &data_dir,
                            range_days,
                            agent_for_local.as_deref(),
                            None,
                        );
                        let lf = Self::collect_local_fabushi_usage_dto(
                            local_fabushi_opt.as_deref(),
                            fabushi_dir.as_deref(),
                            &known_bot_names,
                            range_days,
                            agent_for_local.as_deref(),
                        );
                        let m = crate::views::openbot::machine_metrics::sample_host_machine_metrics(
                            &pref_dir,
                        );
                        let st = crate::views::openbot::machine_metrics::sample_local_storage_metrics(
                            &pref_dir,
                        );
                        (ob, lf, m, st)
                    })
                    .await
                    .unwrap_or_else(|_| {
                        (
                            None,
                            None,
                            crate::views::openbot::secondary_pages::MachineResourcesMetrics::default(),
                            crate::views::openbot::secondary_pages::StorageUsageMetrics::default(),
                        )
                    });
                let _ = weak.update(app, |shell, cx| {
                    if let Some(ws) = shell.openbot_workspace.clone() {
                        ws.update(cx, |w, wcx| {
                            w.usage_credits.sync_known_agents(known_agents);
                            w.usage_credits.apply_machine_metrics(machine);
                            w.library_panel.resources = machine;
                            w.library_panel.storage = storage;
                            w.usage_credits.apply_live_sources_with_local_fabushi(
                                None,
                                local_fab_dto.as_ref(),
                                local_analytics.as_ref(),
                                range_days,
                            );
                            wcx.notify();
                        });
                    }
                });
            })
            .detach();
            return;
        };

        if let Some(ws) = self.openbot_workspace.clone() {
            ws.update(cx, |w, wcx| {
                w.usage_credits.sync_known_agents(known_agents.clone());
                w.usage_credits.is_loading = true;
                w.usage_credits.sync_error = None;
                wcx.notify();
            });
        }

        let runtime = fence.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let selected_bot_uid = selected_agent
                .as_deref()
                .and_then(|s| s.trim().parse::<u64>().ok());
            let usage_res = fence
                .client
                .hermes
                .usage_stats_for_range(&fence.token, selected_bot_uid, range_days)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let bal_res = fence
                .client
                .wallet_balance_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let txs_res = if fence.preflight_ui(&weak, app).await {
                fence
                    .client
                    .wallet_transactions_with_token(&fence.token, fence.client_epoch)
                    .await
                    .unwrap_or_default()
            } else {
                return;
            };
            let agent_for_local = selected_agent.clone();
            let (local_analytics, local_fab_dto, machine, storage) = runtime
                .spawn_blocking(move || {
                    let ob = load_openbot_host_analytics_scoped(
                        &data_dir,
                        range_days,
                        agent_for_local.as_deref(),
                        None,
                    );
                    let lf = Self::collect_local_fabushi_usage_dto(
                        local_fabushi_opt.as_deref(),
                        fabushi_dir.as_deref(),
                        &known_bot_names,
                        range_days,
                        agent_for_local.as_deref(),
                    );
                    let m = crate::views::openbot::machine_metrics::sample_host_machine_metrics(
                        &pref_dir,
                    );
                    let st = crate::views::openbot::machine_metrics::sample_local_storage_metrics(
                        &pref_dir,
                    );
                    (ob, lf, m, st)
                })
                .await
                .unwrap_or_else(|_| {
                    (
                        None,
                        None,
                        crate::views::openbot::secondary_pages::MachineResourcesMetrics::default(),
                        crate::views::openbot::secondary_pages::StorageUsageMetrics::default(),
                    )
                });

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Some(ref b) = bal_res {
                    crate::views::app_shell::shell_settings_sync::apply_wallet_to_shell(
                        shell, b, &txs_res, cx,
                    );
                    let credits_chip = (b.stars_balance > 0).then(|| b.stars_balance.to_string());
                    shell.apple_sidebar.update(cx, |sb, scx| {
                        sb.set_credits_balance_label(credits_chip);
                        scx.notify();
                    });
                }
                let (hermes_opt, err_opt) = match usage_res {
                    Ok(u) => (Some(u), None),
                    Err(e) => (None, Some(e.to_string())),
                };
                if let Some(ws) = shell.openbot_workspace.clone() {
                    ws.update(cx, |w, wcx| {
                        let active_range = w.usage_credits.selected_range_days.clamp(1, 365);
                        if active_range != range_days {
                            return;
                        }
                        if w.usage_credits.selected_agent_id != selected_agent {
                            return;
                        }
                        w.usage_credits.sync_known_agents(known_agents);
                        w.usage_credits.apply_machine_metrics(machine);
                        w.library_panel.resources = machine;
                        w.library_panel.storage = storage;
                        w.usage_credits.apply_live_sources_with_local_fabushi(
                            hermes_opt.as_ref(),
                            local_fab_dto.as_ref(),
                            local_analytics.as_ref(),
                            range_days,
                        );
                        if hermes_opt.is_none()
                            && local_fab_dto.is_none()
                            && local_analytics.is_none()
                        {
                            w.usage_credits.sync_error = err_opt.map(|msg| {
                                if w.lang_id.starts_with("zh") {
                                    format!("无法加载服务器计费数据: {msg}")
                                } else {
                                    format!("Failed to load live billing data: {msg}")
                                }
                            });
                        }
                        wcx.notify();
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Switches `AppShell` into the 1:1 OpenBot Workspace surface (`ActiveWorkspacePanel::OpenBot`),
    /// occluding any native browser webview and synchronizing `NavRail` without mutating Telegram state.
    pub fn open_openbot_workspace(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<OpenBotWorkspaceShell> {
        self.hide_browser_native_webview(cx);
        self.ime.clear_preedit();
        self.bot_browser.ime_preedit_input_gen = None;
        let ws = self.ensure_openbot_workspace(cx);
        self.active_panel = ActiveWorkspacePanel::OpenBot;
        self.last_handled_nav_dest = Some(NavDestination::OpenBot);
        self.nav_rail.update(cx, |r, r_cx| {
            r.set_active_destination(NavDestination::OpenBot);
            r_cx.notify();
        });
        if matches!(
            ws.read(cx).active_page,
            crate::views::openbot::OpenBotPage::Usage | crate::views::openbot::OpenBotPage::Credits
        ) {
            self.refresh_openbot_usage_and_credits(cx);
        }
        self.sync_apple_sidebar_to_active_panel(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
        ws
    }

    /// Mutates `AppPreferences`, persists to disk + `Localstorage`, syncs `SettingsRouter`,
    /// updates locale flag, and propagates active theme/locale across child views.
    pub fn update_preferences<F>(&mut self, cx: &mut Context<Self>, f: F)
    where
        F: FnOnce(&mut AppPreferences),
    {
        f(&mut self.preferences);
        if let Err(e) = self.preferences.save_to_dir(&self.preferences_dir) {
            eprintln!("[AppShell] Failed to persist preferences.json: {e}");
        }
        if let Err(e) = self
            .preferences
            .sync_to_localstorage(&mut self.local_storage)
        {
            eprintln!("[AppShell] Failed to sync Localstorage TDF settings: {e}");
        }
        let prefs_snapshot = self.preferences.clone();
        self.theme_state.is_chinese_locale =
            prefs_snapshot.localization.language_code.starts_with("zh");
        self.theme_state.bubble_radius_px = prefs_snapshot.appearance.bubble_radius;
        self.settings_router
            .update(cx, |r, rcx| r.sync_preferences(prefs_snapshot, rcx));
        self.sync_theme_and_locale_to_views(cx);
        self.ensure_openbot_chrome_palette(cx);
        self.sync_point_and_chat_theme_and_locale();
        self.sync_keep_awake_from_preferences(cx);
        self.refresh_whats_new_for_locale_change(cx);
        cx.notify();
    }

    /// Synchronizes the cross-platform OS keep-awake controller and every live Mini App
    /// `BotAttachWebView` instance with `self.preferences.keep_awake_when_locked`.
    pub fn sync_keep_awake_from_preferences(&mut self, cx: &mut Context<Self>) {
        let enabled = self.preferences.keep_awake_when_locked;
        let _ = self.keep_awake.set_enabled(enabled);
        for ov in self.all_miniapp_entities() {
            ov.update(cx, |w, wcx| {
                w.set_keep_awake_when_locked(enabled, wcx);
            });
        }
        if let Some(game_wv) = self.overlays.floating_dock.game_webview.clone() {
            game_wv.update(cx, |w, wcx| {
                w.set_keep_awake_when_locked(enabled, wcx);
            });
        }
    }

    /// Returns `true` when a non-empty local passcode hash is configured.
    pub fn has_local_passcode_configured(&self) -> bool {
        self.preferences
            .local_passcode_hash
            .as_deref()
            .is_some_and(|h| !h.is_empty())
    }

    /// Refreshes the user-activity timestamp used for idle auto-lock checks.
    pub fn record_user_activity(&mut self) {
        self.overlays.last_user_activity = std::time::Instant::now();
    }

    /// Returns the monotonic account generation fence for discarding stale async responses.
    pub fn account_generation(&self) -> u64 {
        self.session_sync.account_generation()
    }

    /// Activates the blocking passcode lockscreen if a local passcode is configured.
    /// Stashes any unsent pending media/attachments and active media editor modal across lock.
    pub fn lock_app_now(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.has_local_passcode_configured() {
            return false;
        }
        let editor_source = self.overlays.pending_media_editor_source.take();
        let composer_attachments = self.composer.update(cx, |comp, ccx| {
            let taken = std::mem::take(&mut comp.editor.attachments);
            if !taken.is_empty() {
                ccx.notify();
            }
            taken
        });
        let media_editor_modal = self.modal_container.update(cx, |mc, mcx| {
            let stashed = match mc.dialog.kind.as_ref() {
                Some(ModalDialogKind::MediaEditor {
                    initial_caption,
                    is_video,
                }) => Some(
                    crate::views::app_shell::shell_state::StashedMediaEditorModal {
                        initial_caption: initial_caption.clone(),
                        is_video: *is_video,
                        crop_aspect: mc.dialog.crop_aspect.clone(),
                        rotation_deg: mc.dialog.rotation_deg,
                        media_spoiler: mc.dialog.media_spoiler,
                        send_uncompressed: mc.dialog.send_uncompressed,
                        primary_input: mc.dialog.primary_input.clone(),
                        media_editor_confirm_discard: mc.dialog.media_editor_confirm_discard,
                    },
                ),
                _ => None,
            };
            if stashed.is_some() {
                mc.hide_all();
                mcx.notify();
            }
            stashed
        });
        let stashed = crate::views::app_shell::shell_state::StashedPendingMedia {
            editor_source,
            composer_attachments,
            media_editor_modal,
        };
        if !stashed.is_empty() {
            self.overlays.stashed_pending_media = Some(stashed);
        }
        self.overlays.is_passcode_locked = true;
        self.overlays.passcode_unlock_input.clear();
        self.overlays.passcode_unlock_error = None;
        self.global_search_modal = None;
        self.command_palette = None;
        self.usage_dialog = None;
        self.overlay_stack.deactivate("command_palette");
        self.overlay_stack.deactivate("modal");
        self.tab_hint_state.cancel_tab_hints();
        self.flush_draft_journal_on_lifecycle(FlushReason::Hide, cx);
        self.channel_create_dialog = None;
        self.overlays.media_viewer_overlay = None;
        self.overlays.iv_viewer_overlay = None;
        let _ = self.rtc_talk.audio_player.pause();
        self.audio_player_bar.update(cx, |bar, bcx| {
            bar.pause_playback();
            bcx.notify();
        });
        self.window_runtime.controller.clear_all_toasts();
        self.clear_ime_and_blur_content_hub_for_transition(false, cx);
        self.blur_composer_and_cancel_ime(cx);
        self.occlude_browser_for_overlay(cx);
        self.occlude_community_for_overlay(cx);
        self.reconcile_chat_scoped_toasts(cx);
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref lp) = sr.settings_local_passcode {
                lp.update(scx, |lp, lpcx| {
                    lp.is_locked = true;
                    lpcx.notify();
                });
            }
        });
        cx.notify();
        true
    }

    fn restore_stashed_pending_media(&mut self, cx: &mut Context<Self>) {
        if let Some(stashed) = self.overlays.stashed_pending_media.take() {
            if let Some(src) = stashed.editor_source {
                self.overlays.pending_media_editor_source = Some(src);
            }
            if !stashed.composer_attachments.is_empty() {
                self.composer.update(cx, |comp, ccx| {
                    comp.editor.attachments = stashed.composer_attachments;
                    ccx.notify();
                });
            }
            if let Some(modal) = stashed.media_editor_modal {
                self.open_modal_dialog(
                    tr_str(self.active_lang_id(), "编辑媒体", "Edit Media"),
                    ModalDialogKind::MediaEditor {
                        initial_caption: modal.initial_caption,
                        is_video: modal.is_video,
                    },
                    520.0,
                    560.0,
                    cx,
                );
                self.modal_container.update(cx, |mc, mcx| {
                    mc.dialog.crop_aspect = modal.crop_aspect;
                    mc.dialog.rotation_deg = modal.rotation_deg;
                    mc.dialog.media_spoiler = modal.media_spoiler;
                    mc.dialog.send_uncompressed = modal.send_uncompressed;
                    mc.dialog.primary_input = modal.primary_input;
                    mc.dialog.media_editor_confirm_discard = modal.media_editor_confirm_discard;
                    mcx.notify();
                });
            }
        }
    }

    /// Verifies `pin` against `preferences.local_passcode_hash`, enforces monotonic unlock backoff,
    /// and restores any stashed pending unsent media/attachments on successful unlock.
    pub fn try_unlock_with_passcode(&mut self, pin: &str, cx: &mut Context<Self>) -> bool {
        if let Some(lockout_until) = self.overlays.passcode_lockout_until {
            let now = std::time::Instant::now();
            if now < lockout_until {
                let remaining = lockout_until
                    .saturating_duration_since(now)
                    .as_secs()
                    .max(1);
                let err = if self.active_lang_id().starts_with("zh") {
                    format!("尝试次数过多，请等待 {remaining} 秒后再试")
                } else {
                    format!("Too many failed attempts. Try again in {remaining}s.")
                };
                self.overlays.passcode_unlock_input.clear();
                self.overlays.passcode_unlock_error = Some(err);
                cx.notify();
                return false;
            }
            self.overlays.passcode_lockout_until = None;
        }
        let Some(expected) = self.preferences.local_passcode_hash.as_deref() else {
            self.overlays.is_passcode_locked = false;
            self.overlays.passcode_unlock_input.clear();
            self.overlays.passcode_unlock_error = None;
            self.overlays.passcode_bad_tries = 0;
            self.overlays.passcode_lockout_until = None;
            self.restore_stashed_pending_media(cx);
            self.clear_all_ime_preedits(cx);
            cx.notify();
            return true;
        };
        if SettingsLocalPasscodeSections::verify_passcode_against_hash(pin, expected) {
            self.overlays.is_passcode_locked = false;
            self.overlays.passcode_unlock_input.clear();
            self.overlays.passcode_unlock_error = None;
            self.overlays.passcode_bad_tries = 0;
            self.overlays.passcode_lockout_until = None;
            self.restore_stashed_pending_media(cx);
            self.clear_all_ime_preedits(cx);
            self.record_user_activity();
            self.settings_router.update(cx, |sr, scx| {
                if let Some(ref lp) = sr.settings_local_passcode {
                    lp.update(scx, |lp, lpcx| {
                        lp.is_locked = false;
                        lp.bad_tries = 0;
                        lpcx.notify();
                    });
                }
            });
            cx.notify();
            true
        } else {
            self.overlays.passcode_bad_tries = self.overlays.passcode_bad_tries.saturating_add(1);
            let backoff_secs = crate::views::app_shell::shell_state::passcode_backoff_seconds(
                self.overlays.passcode_bad_tries,
            );
            if backoff_secs > 0 {
                self.overlays.passcode_lockout_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(backoff_secs));
            }
            let err = if backoff_secs > 0 {
                if self.active_lang_id().starts_with("zh") {
                    format!("本地锁定密码不正确，请等待 {backoff_secs} 秒后重试")
                } else {
                    format!("Incorrect passcode. Please wait {backoff_secs}s before trying again.")
                }
            } else {
                tr_str(
                    self.active_lang_id(),
                    "本地锁定密码不正确，请重试",
                    "Incorrect passcode. Please try again.",
                )
                .to_string()
            };
            self.overlays.passcode_unlock_input.clear();
            self.overlays.passcode_unlock_error = Some(err);
            let bad_tries = self.overlays.passcode_bad_tries;
            self.settings_router.update(cx, |sr, scx| {
                if let Some(ref lp) = sr.settings_local_passcode {
                    lp.update(scx, |lp, lpcx| {
                        lp.bad_tries = bad_tries;
                        lpcx.notify();
                    });
                }
            });
            cx.notify();
            false
        }
    }

    /// Submits the currently typed PIN on the passcode lockscreen.
    pub fn submit_passcode_unlock_input(&mut self, cx: &mut Context<Self>) -> bool {
        let pin = self.overlays.passcode_unlock_input.clone();
        self.try_unlock_with_passcode(&pin, cx)
    }

    /// Locks the app when `auto_lock_seconds > 0` and idle duration meets/exceeds it.
    pub fn check_idle_auto_lock(&mut self, elapsed_secs: u64, cx: &mut Context<Self>) -> bool {
        if self.is_authenticated
            && !self.overlays.is_passcode_locked
            && self.has_local_passcode_configured()
            && self.preferences.auto_lock_seconds > 0
            && elapsed_secs >= self.preferences.auto_lock_seconds
        {
            return self.lock_app_now(cx);
        }
        false
    }

    /// Returns `true` when `+` Apple compose picker or any creation/contacts modal is active.
    pub fn is_compose_or_creation_modal_active(&self, cx: &App) -> bool {
        let sb = self.sidebar.read(cx);
        let is_apple_compose = self.theme_state.palette.is_apple_style() && sb.is_plus_menu_open;
        let create_bot_modal_open = self
            .miniapps
            .create_bot_box
            .as_ref()
            .is_some_and(|b| b.read(cx).is_visible);
        let creation_dialog_open = {
            let mc = self.modal_container.read(cx);
            mc.is_modal_active()
                && matches!(
                    mc.dialog.kind,
                    Some(
                        ModalDialogKind::NewChannel
                            | ModalDialogKind::NewGroup
                            | ModalDialogKind::AddContact
                            | ModalDialogKind::Contacts
                    )
                )
        };
        is_apple_compose
            || sb.active_creation_modal.is_some()
            || sb.is_contacts_modal_open
            || create_bot_modal_open
            || creation_dialog_open
    }

    /// Returns `true` when the bottom `CanonicalComposer` must be hidden (empty `+` compose,
    /// creation in flight, creation/contacts modals, or unstarted bot `START` bar).
    pub fn should_hide_composer(&self, cx: &App) -> bool {
        let sb = self.sidebar.read(cx);
        let is_apple_compose_mode =
            self.theme_state.palette.is_apple_style() && sb.is_plus_menu_open;
        let compose_has_recipients = !sb.compose_draft.selected_recipients.is_empty();
        let compose_pending_creation = sb.compose_draft.pending_creation.is_some();
        let contacts_open = sb.is_contacts_modal_open;
        let creation_modal = sb.active_creation_modal.is_some();
        let create_bot_modal_open = self
            .miniapps
            .create_bot_box
            .as_ref()
            .is_some_and(|b| b.read(cx).is_visible);
        let creation_dialog_open = {
            let mc = self.modal_container.read(cx);
            mc.is_modal_active()
                && matches!(
                    mc.dialog.kind,
                    Some(
                        ModalDialogKind::NewChannel
                            | ModalDialogKind::NewGroup
                            | ModalDialogKind::AddContact
                            | ModalDialogKind::Contacts
                    )
                )
        };
        let show_bot_start_bar = !is_apple_compose_mode && self.stage.read(cx).show_bot_start_bar;
        (is_apple_compose_mode && (!compose_has_recipients || compose_pending_creation))
            || creation_modal
            || contacts_open
            || create_bot_modal_open
            || creation_dialog_open
            || show_bot_start_bar
            || matches!(
                self.active_panel,
                ActiveWorkspacePanel::Browser
                    | ActiveWorkspacePanel::Community
                    | ActiveWorkspacePanel::Scenes
                    | ActiveWorkspacePanel::OrcaBots
                    | ActiveWorkspacePanel::OrcaIde
                    | ActiveWorkspacePanel::OpenBot
                    | ActiveWorkspacePanel::RemoteComputers
                    | ActiveWorkspacePanel::ContentHub(_)
            )
            || self.is_publish_review_modal_active(cx)
    }

    /// Flushes the active chat's unsent draft and isolates `CanonicalComposer` for `+` / creation.
    pub(crate) fn enter_compose_or_modal_isolation(&mut self, cx: &mut Context<Self>) {
        if self.composer.read(cx).is_compose_isolated {
            return;
        }
        let active_cid = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        if let Some(cid) = active_cid {
            self.flush_pending_draft_for_chat(cid, cx);
        }
        let snapshot = {
            let c = self.composer.read(cx);
            ComposeIsolationSnapshot {
                chat_id: active_cid,
                replying_to: c.replying_to.clone(),
                editing_message: c.editing_message.clone(),
                attachments: c.editor.attachments.clone(),
                bot_keyboard: c.bot_keyboard.has_markup().then(|| c.bot_keyboard.clone()),
                is_bot_keyboard_open: c.is_bot_keyboard_open,
            }
        };
        self.compose_isolation_snapshot = Some(snapshot);
        self.composer.update(cx, |c, ccx| {
            c.reset_for_compose_picker(Some(ccx));
            ccx.notify();
        });
        self.sync_compose_state_to_composer(true, cx);
        self.reconcile_chat_scoped_toasts(cx);
    }

    pub(crate) fn clear_compose_isolation_snapshot(&mut self) {
        self.compose_isolation_snapshot = None;
    }

    /// Returns `true` only when a legacy fullscreen/modal-sheet `MiniAppOverlay` (Z #5a)
    /// is open and unminimized. Embedded right-sidebar (`SidePanel`) and chat-bound floating
    /// (`FloatingWindow`) Mini Apps coexist with the chat workspace and must never occlude
    /// composer focus, inline searches, global shortcuts, or toasts.
    pub(crate) fn has_active_modal_miniapp_overlay(&self, cx: &App) -> bool {
        !self.miniapps.is_miniapp_minimized
            && self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
                let r = ov.read(cx);
                r.presentation_mode
                    == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    && r.is_open
            })
    }

    pub(crate) fn has_blocking_fullscreen_overlay(&self, cx: &App) -> bool {
        self.overlays.computer_overlay.is_some()
            || self.rtc_talk.talk_mode_overlay.is_some()
            || self.overlays.media_viewer_overlay.is_some()
            || self.overlays.iv_viewer_overlay.is_some()
            || self.has_active_modal_miniapp_overlay(cx)
    }

    /// Returns `true` when no strictly higher-Z layer (Z #15..#17: `ComputerWorkbench`,
    /// `PasscodeLock`, `AuthWizard` modal) occludes `PublishReviewModal` (Z #14).
    pub(crate) fn is_publish_review_modal_unoccluded(&self, _cx: &App) -> bool {
        !self.overlays.login_modal_open
            && !self.overlays.is_passcode_locked
            && self.overlays.computer_overlay.is_none()
    }

    /// Returns `true` when no strictly higher-Z overlay (Z #17..#14: `AuthWizard`,
    /// `PasscodeLock`, `ComputerWorkbench`, `PublishReviewModal`) occludes `ModalContainer` (Z #13).
    pub(crate) fn is_modal_container_unoccluded(&self, cx: &App) -> bool {
        self.is_publish_review_modal_unoccluded(cx) && !self.is_publish_review_modal_active(cx)
    }

    /// Returns `true` when no strictly higher-Z layer (Z #17..#13) occludes `AccountPopover` (Z #12).
    pub(crate) fn is_account_popover_unoccluded(&self, cx: &App) -> bool {
        self.is_modal_container_unoccluded(cx) && !self.modal_container.read(cx).is_modal_active()
    }

    /// Returns `true` when `TaskCenter` / `McpTools` (`StudioInput`, Z #10..#11) is active
    /// and NOT occluded by Z #12..#17 (`AccountPopover`, `ModalContainer`, `PublishReviewModal`,
    /// `ComputerWorkbench`, `PasscodeLock`, `AuthWizard`).
    pub(crate) fn is_tasks_workspace_unoccluded(&self, cx: &App) -> bool {
        self.is_account_popover_unoccluded(cx)
            && !self.sidebar.read(cx).is_account_popover_open
            && matches!(
                self.active_panel,
                ActiveWorkspacePanel::McpTools | ActiveWorkspacePanel::TaskCenter
            )
    }

    /// Returns `true` when `Settings` (Z #9) or standalone `RemoteComputers` (which hosts
    /// `settings_router`'s computers workspace) is the active workspace panel and NOT occluded
    /// by any strictly higher-Z layer (Z #17..#12: `AuthWizard`, `PasscodeLock`,
    /// `ComputerWorkbench`, `PublishReviewModal`, `ModalContainer`, `AccountPopover`).
    pub(crate) fn is_settings_unoccluded(&self, cx: &App) -> bool {
        matches!(
            self.active_panel,
            ActiveWorkspacePanel::Settings | ActiveWorkspacePanel::RemoteComputers
        ) && self.is_account_popover_unoccluded(cx)
            && !self.sidebar.read(cx).is_account_popover_open
    }

    /// Returns `true` when no strictly higher-Z layer (Z #17..#8) occludes `CreationModal` (Z #7)
    /// or `ContactsModal` (Z #6).
    pub(crate) fn is_sidebar_modal_unoccluded(&self, cx: &App) -> bool {
        self.is_account_popover_unoccluded(cx)
            && !self.sidebar.read(cx).is_account_popover_open
            && !matches!(
                self.active_panel,
                ActiveWorkspacePanel::McpTools
                    | ActiveWorkspacePanel::TaskCenter
                    | ActiveWorkspacePanel::Settings
                    | ActiveWorkspacePanel::RemoteComputers
                    | ActiveWorkspacePanel::Calls
            )
    }

    /// Returns `true` when the Z #1 base workspace (`Chats` or `ContentHub`) is authenticated
    /// and NOT occluded by any higher-Z layer (Z #2..#17).
    pub(crate) fn is_base_workspace_unoccluded(&self, cx: &App) -> bool {
        if !self.is_sidebar_modal_unoccluded(cx) || self.has_blocking_fullscreen_overlay(cx) {
            return false;
        }
        let sb = self.sidebar.read(cx);
        !sb.is_contacts_modal_open
            && sb.active_creation_modal.is_none()
            && !self
                .miniapps
                .create_bot_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            && self.miniapps.pending_miniapp_confirm.is_none()
            && !self.miniapps.miniapp_tos_modal_open
            && !self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
    }

    /// Returns `true` when the inline `Chats` workspace (Z #1) is authenticated, active, and
    /// NOT occluded by any higher-Z layer (Z #17..#2).
    pub(crate) fn is_chats_inline_unoccluded(&self, cx: &App) -> bool {
        self.active_panel == ActiveWorkspacePanel::Chats && self.is_base_workspace_unoccluded(cx)
    }

    /// Clears all shell/child IME preedits iff no higher-Z modal/panel/lockscreen (Z #6..#17)
    /// sits above the Z #5 MiniApp/Bot overlay stack.
    pub(crate) fn clear_ime_if_no_tier2_to_5_overlay(&mut self, cx: &mut Context<Self>) {
        let sb = self.sidebar.read(cx);
        let sidebar_modal_open = sb.is_contacts_modal_open || sb.active_creation_modal.is_some();
        if self.is_sidebar_modal_unoccluded(cx) && !sidebar_modal_open {
            self.clear_all_ime_preedits(cx);
        }
    }

    /// Returns `true` when no strictly higher-Z overlay (Z #5b..#17) occludes `MiniAppOverlay` (Z #5a).
    pub(crate) fn is_miniapp_overlay_unoccluded(&self, cx: &App) -> bool {
        let sb = self.sidebar.read(cx);
        let sidebar_modal_open = sb.is_contacts_modal_open || sb.active_creation_modal.is_some();
        let above_z5a = self
            .miniapps
            .create_bot_box
            .as_ref()
            .is_some_and(|b| b.read(cx).is_visible)
            || self.miniapps.pending_miniapp_confirm.is_some()
            || self.miniapps.miniapp_tos_modal_open
            || self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible);
        self.is_sidebar_modal_unoccluded(cx) && !sidebar_modal_open && !above_z5a
    }

    /// Clears IME preedits iff `MiniAppOverlay` (Z #5a) is unoccluded by Z #5b..#17.
    pub(crate) fn clear_ime_if_miniapp_unoccluded(&mut self, cx: &mut Context<Self>) {
        if self.is_miniapp_overlay_unoccluded(cx) {
            self.clear_all_ime_preedits(cx);
        }
    }

    /// Prepares shell input state when opening/restoring `MiniAppOverlay` (Z #5a) without
    /// wiping active higher-Z IME (`CreateManagedBotBox` Z #5b or Z #6..#17).
    pub(crate) fn prepare_for_miniapp_overlay_open(&mut self, cx: &mut Context<Self>) {
        self.clear_ime_if_miniapp_unoccluded(cx);
        self.blur_composer_and_cancel_ime(cx);
        self.blur_content_hub_if_focused(cx);
        self.blur_community_if_focused(cx);
    }

    /// Clears IME preedits iff `CreateManagedBotBox` (Z #5b) is unoccluded by Z #5c..#17.
    pub(crate) fn clear_ime_if_create_bot_box_unoccluded(&mut self, cx: &mut Context<Self>) {
        let above_z5b = self.miniapps.pending_miniapp_confirm.is_some()
            || self.miniapps.miniapp_tos_modal_open
            || self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible);
        if !above_z5b {
            self.clear_ime_if_no_tier2_to_5_overlay(cx);
        }
    }

    /// Clears all shell/child IME preedits iff no higher-Z modal/panel/MiniApp-input/lockscreen
    /// (Z #5a/5b..#17) sits above the Z #2..#4 (`TalkMode`/`MediaViewer`/`IvViewer`) layer.
    pub(crate) fn clear_ime_if_below_z5_unoccluded(&mut self, cx: &mut Context<Self>) {
        let create_bot_visible = self
            .miniapps
            .create_bot_box
            .as_ref()
            .is_some_and(|b| b.read(cx).is_visible);
        let miniapp_input_focused = !self.miniapps.is_miniapp_minimized
            && self.miniapps.miniapp_overlay.as_ref().is_some_and(|w| {
                let ov = w.read(cx);
                ov.presentation_mode
                    == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    && ov.is_open
                    && ov.has_focused_text_input()
            });
        if !create_bot_visible && !miniapp_input_focused {
            self.clear_ime_if_no_tier2_to_5_overlay(cx);
        }
    }

    /// Blurs `CanonicalComposer` and cancels any active `ime_machine` composition,
    /// notifying `self.composer` iff `is_input_focused` or `ime_machine.is_composing()` changed.
    pub(crate) fn blur_composer_and_cancel_ime(&mut self, cx: &mut Context<Self>) -> bool {
        self.composer.update(cx, |c, ccx| {
            let changed = c.on_focus_lost();
            if changed {
                ccx.notify();
            }
            changed
        })
    }

    fn blur_content_hub_if_focused(&mut self, cx: &mut Context<Self>) {
        self.content_hub.update(cx, |h, hcx| {
            if h.active_input != crate::views::content_hub::ContentHubInputTarget::None {
                h.blur_input();
                hcx.notify();
            }
        });
    }

    pub(crate) fn blur_community_if_focused(&mut self, cx: &mut Context<Self>) {
        self.community_ime_preedit_input_gen = None;
        if let Some(cw) = self.community_workspace.clone() {
            if cw.read(cx).has_focused_text_input() {
                cw.update(cx, |w, wcx| w.blur_active_input(wcx));
            }
        }
    }

    /// Prepares shell input state when opening `ComputerWorkbench` (Z #15, below `PasscodeLock`
    /// and above `PublishReviewModal`/`ModalContainer`).
    pub(crate) fn prepare_for_computer_overlay_open(&mut self, cx: &mut Context<Self>) {
        if !self.overlays.is_passcode_locked {
            self.clear_all_ime_preedits(cx);
        }
        self.blur_composer_and_cancel_ime(cx);
        self.blur_content_hub_if_focused(cx);
        self.blur_community_if_focused(cx);
    }

    /// Prepares shell input state when opening/restoring a Z #5 MiniApp/Bot overlay
    /// (`MiniApp`, `PendingMiniAppConfirm`, `BotProfileBox`, `MiniAppToS`).
    pub(crate) fn prepare_for_lower_z_overlay_open(&mut self, cx: &mut Context<Self>) {
        self.clear_ime_if_no_tier2_to_5_overlay(cx);
        self.blur_composer_and_cancel_ime(cx);
        self.blur_content_hub_if_focused(cx);
        self.blur_community_if_focused(cx);
    }

    /// Prepares shell input state when opening a Z #2..#4 overlay (`TalkMode`, `MediaViewer`, `IvViewer`).
    pub(crate) fn prepare_for_media_or_call_overlay_open(&mut self, cx: &mut Context<Self>) {
        self.clear_ime_if_below_z5_unoccluded(cx);
        self.blur_composer_and_cancel_ime(cx);
        self.blur_content_hub_if_focused(cx);
        self.blur_community_if_focused(cx);
    }

    pub(crate) fn can_focus_chat_composer(&self, cx: &App) -> bool {
        self.is_chats_inline_unoccluded(cx) && !self.is_non_composer_text_capturing(cx)
    }

    /// Finalizes exiting compose isolation after switching `stage`/`inspector` to `chat_id`,
    /// discarding any pre-switch snapshot for the prior chat and hydrating the new chat's
    /// send-as options, mention candidates, and miniapp/bot controls.
    pub(crate) fn finish_compose_isolation_for_switched_chat(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.clear_compose_isolation_snapshot();
        if self.is_compose_or_creation_modal_active(cx) {
            return;
        }
        if !self.composer.read(cx).is_compose_isolated {
            return;
        }
        let saved_draft = self
            .session_sync
            .last_draft_text_by_chat
            .get(&chat_id)
            .cloned()
            .or_else(|| {
                if self.is_e2ee_chat(chat_id) {
                    None
                } else {
                    self.client
                        .local_store
                        .get_draft(ChatId(chat_id as i64))
                        .map(|d| d.text)
                }
            })
            .unwrap_or_default();
        let cached_send_as_list = self
            .session_sync
            .send_as_peers
            .list(&SendAsKey::message(chat_id))
            .to_vec();
        let cached_chosen_send_as = self.session_sync.send_as_peers.chosen(chat_id);
        let focus_composer = self.can_focus_chat_composer(cx);
        self.composer.update(cx, |c, ccx| {
            c.is_compose_isolated = false;
            if saved_draft.is_empty() {
                c.clear();
            } else {
                c.set_text(saved_draft);
            }
            c.cancel_reply_or_edit();
            c.editor.attachments.clear();
            c.submitted_attachment = None;
            c.pending_attached_files = None;
            c.clear_bot_reply_keyboard();
            c.set_send_as_options(cached_send_as_list, cached_chosen_send_as);
            c.is_input_focused = focus_composer;
            ccx.notify();
        });
        self.sync_composer_mention_candidates(chat_id, None, cx);
        self.sync_compose_state_to_composer(true, cx);
        self.sync_composer_and_inspector_miniapp_state(cx);
    }

    /// Restores the active chat's composer state (draft, reply/edit/attachments snapshot,
    /// send-as options, mentions, bot menu) when exiting `+` / creation modals without switching
    /// to a different chat.
    pub(crate) fn exit_compose_or_modal_isolation(
        &mut self,
        restore_same_chat_draft: bool,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.compose_isolation_snapshot.take();
        if !self.composer.read(cx).is_compose_isolated {
            return;
        }
        let active_cid = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let saved_draft = active_cid.map(|cid| {
            self.session_sync
                .last_draft_text_by_chat
                .get(&cid)
                .cloned()
                .or_else(|| {
                    if self.is_e2ee_chat(cid) {
                        None
                    } else {
                        self.client
                            .local_store
                            .get_draft(ChatId(cid as i64))
                            .map(|d| d.text)
                    }
                })
                .unwrap_or_default()
        });
        let send_as_opts = active_cid
            .map(|cid| {
                (
                    self.session_sync
                        .send_as_peers
                        .list(&SendAsKey::message(cid))
                        .to_vec(),
                    self.session_sync.send_as_peers.chosen(cid),
                )
            })
            .unwrap_or_default();
        let focus_composer = self.can_focus_chat_composer(cx);

        self.composer.update(cx, |c, ccx| {
            c.is_compose_isolated = false;
            if restore_same_chat_draft {
                c.submitted_attachment = None;
                c.pending_attached_files = None;
                if let Some(ref snap) = snapshot.as_ref().filter(|snap| snap.chat_id == active_cid)
                {
                    c.replying_to = snap.replying_to.clone();
                    c.editing_message = snap.editing_message.clone();
                    c.editor.attachments = snap.attachments.clone();
                    if let Some(ref kb) = snap.bot_keyboard {
                        c.bot_keyboard = kb.clone();
                        c.is_bot_keyboard_open = snap.is_bot_keyboard_open;
                    }
                } else {
                    c.cancel_reply_or_edit();
                    c.editor.attachments.clear();
                    c.clear_bot_reply_keyboard();
                }
                let draft = saved_draft.unwrap_or_default();
                if draft.is_empty() {
                    c.clear();
                } else {
                    c.set_text(draft);
                }
            }
            c.set_send_as_options(send_as_opts.0, send_as_opts.1);
            c.is_input_focused = focus_composer;
            ccx.notify();
        });
        if let Some(cid) = active_cid {
            self.sync_composer_mention_candidates(cid, None, cx);
        }
        self.sync_compose_state_to_composer(true, cx);
        self.sync_composer_and_inspector_miniapp_state(cx);
    }

    /// Syncs dynamic compose placeholder and send-disabled state onto `CanonicalComposer`
    /// while Apple/Grok compose mode is active, resetting both when leaving compose mode.
    pub fn sync_compose_state_to_composer(&self, notify_composer: bool, cx: &mut Context<Self>) {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let is_isolated_mode = self.is_compose_or_creation_modal_active(cx);
        let hide_composer = self.should_hide_composer(cx);
        let show_bot_start_bar = self.stage.read(cx).show_bot_start_bar;
        let chats_unoccluded = self.is_chats_inline_unoccluded(cx);
        let cannot_focus = hide_composer || show_bot_start_bar || !chats_unoccluded;
        let (placeholder_override, send_disabled) = {
            let sb = self.sidebar.read(cx);
            if pal.is_apple_style() && sb.is_plus_menu_open {
                (
                    Some(sb.compose_placeholder_text(&lang)),
                    sb.compose_draft.selected_recipients.is_empty()
                        || sb.compose_draft.pending_creation.is_some(),
                )
            } else {
                (None, false)
            }
        };
        let normalized_placeholder = placeholder_override.filter(|s| !s.trim().is_empty());
        let (needs_defensive_reset, needs_update) = {
            let c = self.composer.read(cx);
            let defensive = is_isolated_mode && !c.is_compose_isolated;
            let isolated_dirty = is_isolated_mode
                && (c.bot_menu_controls.is_active
                    || !c.bot_slash_commands.is_empty()
                    || c.hermes_slash_enabled
                    || !c.send_as_options.is_empty()
                    || c.selected_send_as_peer_id.is_some()
                    || c.bot_keyboard.has_markup()
                    || c.is_bot_keyboard_open
                    || ((hide_composer || send_disabled || !chats_unoccluded)
                        && (c.is_input_focused || c.ime_machine.is_composing())));
            let unfocus_dirty = !is_isolated_mode
                && cannot_focus
                && (c.is_input_focused || c.ime_machine.is_composing());
            let prop_dirty = c.compose_placeholder_override != normalized_placeholder
                || c.compose_send_disabled != send_disabled;
            (
                defensive,
                notify_composer || defensive || isolated_dirty || unfocus_dirty || prop_dirty,
            )
        };
        if !needs_update {
            return;
        }
        self.composer.update(cx, |c, ccx| {
            if needs_defensive_reset {
                if notify_composer {
                    c.reset_for_compose_picker(Some(ccx));
                } else {
                    c.clear_bot_menu_without_notify(ccx);
                    c.clear_bot_slash_commands();
                    c.set_hermes_slash_enabled(false);
                    c.hermes_ac_pinned_by_button = false;
                    c.cancel_reply_or_edit();
                    c.set_send_as_options(Vec::new(), None);
                    c.editor.attachments.clear();
                    c.submitted_attachment = None;
                    c.pending_attached_files = None;
                    c.autocomplete.mention_rows.clear();
                    c.autocomplete.all_mention_candidates.clear();
                    c.autocomplete.mention_role_hints.clear();
                    if c.ime_machine.is_composing() {
                        c.ime_machine.on_ime_cancel();
                        c.sync_autocomplete();
                    }
                    c.clear();
                    c.clear_bot_reply_keyboard();
                    c.is_input_focused = false;
                    c.is_compose_isolated = true;
                    self.prev_composer_focused.set(false);
                }
            } else if is_isolated_mode {
                if c.bot_menu_controls.is_active {
                    if notify_composer {
                        c.clear_bot_menu(Some(ccx));
                    } else {
                        c.clear_bot_menu_without_notify(ccx);
                    }
                }
                if !c.bot_slash_commands.is_empty() {
                    c.clear_bot_slash_commands();
                }
                if c.hermes_slash_enabled {
                    c.set_hermes_slash_enabled(false);
                    c.hermes_ac_pinned_by_button = false;
                }
                if !c.send_as_options.is_empty() || c.selected_send_as_peer_id.is_some() {
                    c.send_as_options.clear();
                    c.selected_send_as_peer_id = None;
                }
                if c.bot_keyboard.has_markup() || c.is_bot_keyboard_open {
                    c.clear_bot_reply_keyboard();
                }
                if (hide_composer || send_disabled || !chats_unoccluded)
                    && (c.is_input_focused || c.ime_machine.is_composing())
                {
                    if c.ime_machine.is_composing() {
                        c.ime_machine.on_ime_cancel();
                        c.sync_autocomplete();
                    }
                    c.is_input_focused = false;
                    if !notify_composer {
                        self.prev_composer_focused.set(false);
                    }
                }
            } else if cannot_focus && (c.is_input_focused || c.ime_machine.is_composing()) {
                if c.ime_machine.is_composing() {
                    c.ime_machine.on_ime_cancel();
                    c.sync_autocomplete();
                }
                c.is_input_focused = false;
                if !notify_composer {
                    self.prev_composer_focused.set(false);
                }
            }
            c.set_compose_placeholder_override(normalized_placeholder);
            c.set_compose_send_disabled(send_disabled);
            if notify_composer {
                ccx.notify();
            }
        });
    }

    /// Returns `true` when the centered Dot-style Bot Identity & Avatar edit modal is open.
    pub fn is_bot_identity_edit_modal_active(&self, cx: &gpui::App) -> bool {
        let insp = self.inspector.read(cx);
        insp.is_open
            && insp.avatar_editor_open
            && insp.profile.is_bot
            && insp.profile.is_viewer_owner
            && insp.active_fabushi_bot.is_some()
    }

    pub fn has_blocking_overlay(&self, cx: &gpui::App) -> bool {
        let sb = self.sidebar.read(cx);
        sb.is_contacts_modal_open
            || sb.active_creation_modal.is_some()
            || self.modal_container.read(cx).is_modal_active()
            || self.downloads_manager.read(cx).is_open
            || self.is_bot_identity_edit_modal_active(cx)
            || self
                .miniapps
                .create_bot_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self.miniapps.pending_miniapp_confirm.is_some()
            || self.miniapps.miniapp_tos_modal_open
            || self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self.active_panel != ActiveWorkspacePanel::Chats
            || self.overlays.login_modal_open
            || self.overlays.is_passcode_locked
            || self.overlays.whats_new.open
            || self.usage_dialog.is_some()
            || self.command_palette.is_some()
            || self.rtc_talk.talk_mode_overlay.is_some()
            || self.overlays.media_viewer_overlay.is_some()
            || self.overlays.iv_viewer_overlay.is_some()
            || self.overlays.computer_overlay.is_some()
            || self.global_search_modal.is_some()
            || self.channel_create_dialog.is_some()
            || self.is_publish_review_modal_active(cx)
            || self.has_active_modal_miniapp_overlay(cx)
    }

    pub fn is_chat_visible_for_toast(&self, chat_id: u64, cx: &gpui::App) -> bool {
        let sb = self.sidebar.read(cx);
        !self.overlays.login_modal_open
            && !sb.is_plus_menu_open
            && !self.is_compose_or_creation_modal_active(cx)
            && !self.has_blocking_overlay(cx)
            && self.stage.read(cx).active_chat_id == Some(chat_id)
    }

    pub fn show_toast(
        &mut self,
        text: impl Into<String>,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(cid) = self
            .stage
            .read(cx)
            .active_chat_id
            .filter(|&cid| self.is_chat_visible_for_toast(cid, cx))
        {
            self.show_chat_toast(cid, text, duration_ms, cx);
            return;
        }
        self.show_non_chat_toast(text, duration_ms, cx);
    }

    pub fn show_chat_toast(
        &mut self,
        chat_id: u64,
        text: impl Into<String>,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.is_chat_visible_for_toast(chat_id, cx) {
            return;
        }
        self.window_runtime
            .controller
            .show_chat_toast(chat_id, text, duration_ms);
        self.schedule_current_toast_dismiss(cx);
        cx.notify();
    }

    pub fn show_non_chat_toast(
        &mut self,
        text: impl Into<String>,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        self.window_runtime
            .controller
            .show_non_chat_toast(text, duration_ms);
        self.schedule_current_toast_dismiss(cx);
        cx.notify();
    }

    /// Schedules an id-fenced async auto-dismiss timer for the current window toast if not
    /// already scheduled. Safe to call across re-renders.
    pub fn schedule_current_toast_dismiss(&mut self, cx: &mut Context<Self>) {
        let Some((target_id, duration_ms, is_unset_chat_id)) = self
            .window_runtime
            .controller
            .current_toast
            .as_ref()
            .map(|t| (t.id, t.duration_ms, t.chat_id.is_none()))
        else {
            self.scheduled_toast_id = None;
            return;
        };

        if self.scheduled_toast_id == Some(target_id) {
            return;
        }

        if is_unset_chat_id {
            if let Some(cid) = self
                .stage
                .read(cx)
                .active_chat_id
                .filter(|&cid| self.is_chat_visible_for_toast(cid, cx))
            {
                self.window_runtime
                    .controller
                    .stamp_current_toast_chat_id_if_unset(cid);
            }
        }

        self.scheduled_toast_id = Some(target_id);
        let delay = std::time::Duration::from_millis(duration_ms.max(80));
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor().timer(delay).await;
                let _ = weak_shell.update(app, |shell, cx| {
                    if shell
                        .window_runtime
                        .controller
                        .dismiss_toast_if_id(target_id)
                    {
                        shell.scheduled_toast_id = None;
                        shell.schedule_current_toast_dismiss(cx);
                        cx.notify();
                    }
                });
            },
        )
        .detach();
    }

    pub fn reconcile_chat_scoped_toasts(&mut self, cx: &mut Context<Self>) {
        let cur_chat_id = self.stage.read(cx).active_chat_id;
        let mut stale_chat_ids: Vec<u64> = Vec::new();
        if let Some(old_cid) = self.last_observed_toast_chat_id {
            if cur_chat_id != Some(old_cid) || !self.is_chat_visible_for_toast(old_cid, cx) {
                stale_chat_ids.push(old_cid);
            }
        }
        if let Some(cid) = self
            .window_runtime
            .controller
            .current_toast
            .as_ref()
            .and_then(|t| t.chat_id)
        {
            if !self.is_chat_visible_for_toast(cid, cx) && !stale_chat_ids.contains(&cid) {
                stale_chat_ids.push(cid);
            }
        }
        for t in &self.window_runtime.controller.toast_queue {
            if let Some(cid) = t.chat_id {
                if !self.is_chat_visible_for_toast(cid, cx) && !stale_chat_ids.contains(&cid) {
                    stale_chat_ids.push(cid);
                }
            }
        }
        let mut cleared = false;
        for cid in stale_chat_ids {
            if self.window_runtime.controller.clear_toasts_for_chat(cid) {
                cleared = true;
            }
        }
        self.last_observed_toast_chat_id = cur_chat_id;
        if cleared {
            self.schedule_current_toast_dismiss(cx);
        }
    }

    pub fn is_error_toast_text(text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        text.contains("PROVIDER_ERROR")
            || text.contains("Error:")
            || text.contains("失败")
            || text.contains("错误")
            || lower.contains("failed")
            || lower.contains("error")
    }

    pub fn render_toast_banner_slot(
        &self,
        text: String,
        bottom_gap: f32,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_apple = pal.is_apple_style();
        let is_err = Self::is_error_toast_text(&text);
        let mut toaster_state = crate::views::app_shell::modal_container::OpenBotToasterState::new(
            self.stage.read(cx).reduced_motion,
        );
        toaster_state.push_toast(
            if is_err {
                crate::views::app_shell::modal_container::OpenBotToastTone::Error
            } else {
                crate::views::app_shell::modal_container::OpenBotToastTone::Info
            },
            text.clone(),
            None,
        );
        let toaster_layout =
            crate::views::app_shell::modal_container::compute_toaster_layout(&toaster_state);
        let border_col: Rgba = if is_err {
            TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.55)
        } else if is_apple {
            pal.separator_rgba()
        } else {
            rgb(pal.border_fg).into()
        };
        let card_bg: Rgba = if is_apple {
            TdesktopThemePalette::rgba_with_alpha(pal.menu_bg, 0.96)
        } else {
            rgb(pal.card_bg).into()
        };

        let card = div()
            .id("window-toast-banner")
            .occlude()
            .cursor_pointer()
            .max_w(px(pal.scaled_px(toaster_layout.max_width_px)))
            .min_w(px(0.0))
            .px(px(pal.scaled_px(14.0)))
            .py(px(pal.scaled_px(10.0)))
            .rounded(px(pal.scaled_px(toaster_layout.radius_px)))
            .bg(card_bg)
            .border_1()
            .border_color(border_col)
            .shadow(pal.popover_shadows())
            .flex()
            .items_start()
            .gap(px(pal.scaled_px(8.0)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.window_runtime.controller.dismiss_current_toast();
                    this.schedule_current_toast_dismiss(cx);
                    cx.notify();
                }),
            )
            .when(is_err, |row| {
                row.child(
                    div()
                        .w(px(pal.scaled_px(18.0)))
                        .h(px(pal.scaled_px(18.0)))
                        .mt(px(pal.scaled_px(1.0)))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.16))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(pal.scaled_px(11.0)))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.danger))
                        .child("!"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(pal.scaled_px(12.5)))
                    .line_height(px(pal.scaled_px(17.5)))
                    .font_weight(if is_apple {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(pal.text_primary))
                    .child(text),
            )
            .child(
                div()
                    .id("window-toast-banner-close")
                    .flex_shrink_0()
                    .w(px(pal.scaled_px(20.0)))
                    .h(px(pal.scaled_px(20.0)))
                    .rounded_full()
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgb(pal.menu_hover_bg)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.window_runtime.controller.dismiss_current_toast();
                            this.schedule_current_toast_dismiss(cx);
                            cx.notify();
                        }),
                    )
                    .child(tg_icon(
                        IconName::Close,
                        pal.scaled_px(11.0),
                        pal.text_secondary,
                    )),
            );

        deferred(
            div()
                .absolute()
                .bottom(px(bottom_gap))
                .left(px(pal.scaled_px(16.0)))
                .right(px(pal.scaled_px(16.0)))
                .flex()
                .justify_end()
                .child(card),
        )
        .with_priority(toaster_layout.z_index)
        .into_any_element()
    }

    fn render_toast_banner(
        &self,
        text: String,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_toast_banner_slot(text, pal.scaled_px(24.0), pal, cx)
    }

    /// Returns `true` only when an unoccluded, full interactive native macOS `WKWebView`
    /// (open Mini App host sheet or active Browser `WKWebView` viewport) should be allowed
    /// to retain `NSWindow.firstResponder`. Floating PiP Mini Apps and all GPUI inputs/modals
    /// return `false` so host `GPUIView` owns keyboard and IME routing.
    pub fn should_native_webview_own_keyboard(&self, cx: &App) -> bool {
        if self.overlays.login_modal_open
            || self.overlays.is_passcode_locked
            || self.overlays.whats_new.open
            || self.usage_dialog.is_some()
            || self.global_search_modal.is_some()
            || self.channel_create_dialog.is_some()
            || cx.has_active_drag()
            || self.floating_tabs.resizing_window.is_some()
        {
            return false;
        }
        let no_miniapp_blocker = !self.has_miniapp_top_modal(cx)
            && !self.main_menu_drawer.read(cx).is_open
            && !self.sidebar.read(cx).search_focused;
        let modal_miniapp_owns = no_miniapp_blocker
            && self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
                let r = ov.read(cx);
                r.presentation_mode
                    == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    && r.allows_native_webview_keyboard_focus()
            });
        if modal_miniapp_owns {
            return true;
        }
        let rail_menu_open = {
            let rail = self.apple_sidebar.read(cx);
            rail.more_menu_open || rail.help_menu_open
        };
        let stage_inline_input_active = {
            let st = self.stage.read(cx);
            st.search_open
                || st.model_picker.search_focused
                || st.side_chats_search_focused
                || st.active_bot_card_field.is_some()
        };
        let apple_compose_inline_active = {
            let sb = self.sidebar.read(cx);
            self.theme_state.palette.is_apple_style()
                && sb.is_plus_menu_open
                && !sb.is_contacts_modal_open
                && sb.active_creation_modal.is_none()
        };
        let chat_native_unblocked = self.active_panel == ActiveWorkspacePanel::Chats
            && no_miniapp_blocker
            && !rail_menu_open
            && !self.composer.read(cx).is_input_focused
            && !stage_inline_input_active
            && !apple_compose_inline_active
            && !self.inspector.read(cx).is_bot_input_active()
            && !self.content_hub.read(cx).has_focused_input(false)
            && self.active_focused_side_terminal_id(cx).is_none()
            && !self.bot_fusion.side_panel.browser_address_focused
            && !self.bot_fusion.side_panel.any_dropdown_open()
            && !self.bot_fusion.side_panel.new_tab_search_focused
            && !self.bot_fusion.side_panel.custom_tab_editor_focused;
        if chat_native_unblocked {
            if let Some(active_cid) = self.stage.read(cx).active_chat_id {
                let floating_miniapp_owns = self
                    .floating_tabs
                    .windows_for_chat(active_cid)
                    .into_iter()
                    .any(|fw| {
                        !fw.collapsed
                            && matches!(
                                &fw.content,
                                FloatingTabContent::MiniApp(tab)
                                    if tab.webview.read(cx).has_native_keyboard_focus()
                            )
                    });
                if floating_miniapp_owns {
                    return true;
                }
                let floating_browser_owns = !self
                    .floating_tabs
                    .visible_browser_tab_ids_for_chat(Some(active_cid))
                    .is_empty()
                    && !self.has_browser_shell_blocker(cx)
                    && self.browser_workspace.as_ref().is_some_and(|bw| {
                        let r = bw.read(cx);
                        r.active_engine == crate::views::browser::BrowserEngineKind::WkWebView
                            && !r.drag_passthrough
                    });
                if floating_browser_owns {
                    return true;
                }
            }
            if self.bot_fusion.side_panel.state.open
                && self
                    .bot_fusion
                    .side_panel
                    .active_miniapp_tab()
                    .is_some_and(|tab| tab.webview.read(cx).has_native_keyboard_focus())
            {
                return true;
            }
        }
        let full_browser_owns = self.active_panel == ActiveWorkspacePanel::Browser
            && !self.has_browser_shell_blocker(cx)
            && !self.is_browser_workspace_input_active(cx)
            && !rail_menu_open
            && self.browser_workspace.as_ref().is_some_and(|bw| {
                let bw_read = bw.read(cx);
                bw_read.active_engine == crate::views::browser::BrowserEngineKind::WkWebView
                    && !bw_read.is_workspace_occluded()
                    && !bw_read.has_focused_text_input()
            });
        if full_browser_owns {
            return true;
        }
        let scenes_native_owns = self.active_panel == ActiveWorkspacePanel::Scenes
            && !self.has_browser_shell_blocker(cx)
            && !rail_menu_open
            && self
                .scenes_workspace
                .as_ref()
                .is_some_and(|sw| sw.read(cx).should_native_webview_own_keyboard());
        if scenes_native_owns {
            return true;
        }
        chat_native_unblocked
            && self.is_side_panel_browser_visible()
            && !self.has_browser_shell_blocker(cx)
            && self.browser_workspace.as_ref().is_some_and(|bw| {
                let bw_read = bw.read(cx);
                bw_read.active_engine == crate::views::browser::BrowserEngineKind::WkWebView
                    && bw_read.is_wkwebview_surface_visible()
                    && bw_read.is_native_webview_visible()
            })
    }

    /// Consumes any pending macOS `WKWebView` first-responder claim from an active embedded
    /// SidePanel or FloatingWindow Mini App and blurs GPUI inline text inputs (composer/search/etc.)
    /// so keyboard focus hands off cleanly without `restore_native_host_focus` stealing it back.
    pub fn consume_embedded_miniapp_focus_claims(&mut self, cx: &mut Context<Self>) -> bool {
        if self.overlays.login_modal_open
            || self.active_panel != ActiveWorkspacePanel::Chats
            || self.has_blocking_overlay(cx)
            || self.has_miniapp_top_modal(cx)
            || self.main_menu_drawer.read(cx).is_open
        {
            return false;
        }
        let rail_menu_open = {
            let rail = self.apple_sidebar.read(cx);
            rail.more_menu_open || rail.help_menu_open
        };
        if rail_menu_open {
            return false;
        }
        let mut candidates: Vec<Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>> =
            Vec::new();
        if self.bot_fusion.side_panel.state.open {
            if let Some(tab) = self.bot_fusion.side_panel.active_miniapp_tab() {
                candidates.push(tab.webview.clone());
            }
        }
        if let Some(active_cid) = self.stage.read(cx).active_chat_id {
            for fw in self.floating_tabs.windows_for_chat(active_cid) {
                if !fw.collapsed {
                    if let FloatingTabContent::MiniApp(ref tab) = fw.content {
                        candidates.push(tab.webview.clone());
                    }
                }
            }
        }
        let mut claimed_entity_id: Option<EntityId> = None;
        for wv in candidates {
            let eligible = {
                let r = wv.read(cx);
                r.allows_native_webview_keyboard_focus() && r.has_pending_native_focus_claim()
            };
            if eligible && wv.update(cx, |w, _| w.grant_native_focus_from_claim()) {
                claimed_entity_id = Some(wv.entity_id());
            }
        }
        let Some(winner_id) = claimed_entity_id else {
            return false;
        };
        // Yield any sibling embedded Mini App so at most one WebView holds keyboard focus at a time.
        for ov in self.all_miniapp_entities() {
            if ov.entity_id() != winner_id {
                let needs_yield = {
                    let r = ov.read(cx);
                    r.native_keyboard_focused || r.has_pending_native_focus_claim()
                };
                if needs_yield {
                    ov.update(cx, |w, _| {
                        let _ = w.yield_native_focus_to_host("peer_miniapp_focused");
                    });
                }
            }
        }
        self.blur_all_chats_inline_text_inputs(cx);
        true
    }

    /// Blurs every GPUI inline text input in `ActiveWorkspacePanel::Chats` (composer, searches,
    /// inspector bot input, side-panel address/search/editor/terminal, floating CUA/editor,
    /// and side-panel community feed input) and cancels any active IME preedit so an embedded
    /// browser or Mini App WebView can take keyboard focus without dual cursors or focus snapback.
    pub(crate) fn blur_all_chats_inline_text_inputs(&mut self, cx: &mut Context<Self>) {
        self.clear_all_ime_preedits(cx);
        self.bot_browser.ime_preedit_input_gen = None;
        self.blur_composer_and_cancel_ime(cx);
        self.sidebar.update(cx, |sb, scx| {
            if sb.search_focused {
                sb.search_focused = false;
                scx.notify();
            }
        });
        self.stage.update(cx, |st, stcx| {
            let mut changed = false;
            if st.active_bot_card_field.is_some() {
                st.blur_bot_card_input();
                changed = true;
            }
            if st.search_open {
                st.search_open = false;
                changed = true;
            }
            if st.model_picker.search_focused {
                st.model_picker.search_focused = false;
                changed = true;
            }
            if st.side_chats_search_focused {
                st.side_chats_search_focused = false;
                changed = true;
            }
            if changed {
                stcx.notify();
            }
        });
        self.inspector.update(cx, |ins, icx| {
            if ins.is_bot_input_active() {
                ins.blur_bot_input();
                icx.notify();
            }
        });
        if self.content_hub.read(cx).active_input
            == crate::views::content_hub::ContentHubInputTarget::QuickDrawerSearch
        {
            self.content_hub.update(cx, |h, hcx| {
                h.blur_input();
                hcx.notify();
            });
        }
        if let Some(cw) = self.community_workspace.clone() {
            if cw.read(cx).has_focused_text_input() {
                cw.update(cx, |w, wcx| w.blur_active_input(wcx));
            }
        }
        self.community_ime_preedit_input_gen = None;
        self.blur_side_terminals(cx);
        self.floating_tabs.focused_cua_stream_window_id = None;
        self.floating_tabs.focused_custom_tab_window_id = None;
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.custom_tab_editor_focused = false;
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
    }

    /// Yields keyboard focus from all embedded SidePanel/Floating Mini App WebViews back to host
    /// GPUI (blurring DOM `activeElement`, purging queued `BecameFirstResponder` events, revoking
    /// WebView keyboard focus authorization, and notifying `host.focusChanged { focused: false }`).
    pub fn yield_embedded_miniapp_focus_to_host(&mut self, reason: &str, cx: &mut Context<Self>) {
        for ov in self.all_miniapp_entities() {
            let needs_yield = {
                let r = ov.read(cx);
                r.presentation_mode
                    != crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    || r.native_keyboard_focused
                    || r.has_pending_native_focus_claim()
            };
            if needs_yield {
                ov.update(cx, |w, _| {
                    let _ = w.yield_native_focus_to_host(reason);
                });
            }
        }
    }

    /// Clears any stale native focus claim flags and yields keyboard focus on embedded
    /// SidePanel/Floating Mini App WebViews whenever GPUI UI regains focus so GPUI inputs
    /// (composer/search) never lose focus back to a Mini App.
    pub fn clear_embedded_miniapp_focus_claims(&mut self, cx: &mut Context<Self>) {
        self.yield_embedded_miniapp_focus_to_host("host_input_focused", cx);
    }

    /// Propagates host desktop window activation state (`Window::is_window_active()`) to all live
    /// Mini App entities so backgrounded/unfocused windows immediately enter power-save mode.
    pub fn sync_miniapps_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        for ov in self.all_miniapp_entities() {
            if ov.read(cx).host_window_active != active {
                ov.update(cx, |w, _| {
                    let _ = w.set_host_window_active(active);
                });
            }
        }
    }

    /// Restores macOS `NSWindow.firstResponder` to the host `GPUIView` so GPUI keyboard/IME
    /// input works reliably after any native `WKWebView` interaction or Floating PiP activity.
    pub fn restore_native_host_focus(&self, window: &Window) {
        #[cfg(target_os = "macos")]
        crate::components::bots::restore_gpui_first_responder(window);
        #[cfg(not(target_os = "macos"))]
        let _ = window;
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.window_activation_observed {
            self.window_activation_observed = true;
            cx.observe_window_activation(window, |this, win, cx| {
                let is_active = win.is_window_active();
                this.sync_miniapps_window_active(is_active, cx);
                if is_active {
                    crate::components::ui::notify_caret_activity();
                    if this.composer.read(cx).is_input_focused {
                        this.composer.update(cx, |_, ccx| ccx.notify());
                    }
                    if this.sidebar.read(cx).search_focused {
                        this.sidebar.update(cx, |_, scx| scx.notify());
                    }
                    let stage_has_input = {
                        let st = this.stage.read(cx);
                        st.search_open
                            || st.model_picker.search_focused
                            || st.side_chats_search_focused
                            || st.active_bot_card_field.is_some()
                    };
                    if stage_has_input {
                        this.stage.update(cx, |_, stcx| stcx.notify());
                    }
                    this.on_window_activated_billing_refresh(cx);
                    if cfg!(target_os = "macos")
                        && !cfg!(test)
                        && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
                    {
                        let viewing_remote_perms =
                            this.active_panel == ActiveWorkspacePanel::RemoteComputers
                                || this.overlays.computer_overlay.is_some()
                                || (this.active_panel == ActiveWorkspacePanel::Settings
                                    && this.settings_router.read(cx).settings_section
                                        == SettingsSectionType::Computers);
                        if viewing_remote_perms
                            && crate::platform::mac::macos_permissions_drag::cached_permissions_snapshot()
                                .any_missing()
                        {
                            crate::platform::mac::macos_permissions_drag::request_permissions_refresh(true);
                        }
                    }
                }
                cx.notify();
            })
            .detach();
        }
        self.sync_computers_visibility_and_tailnet_demand(cx);
        crate::ui::defer_drop_evicted_render_images(window);
        #[cfg(target_os = "macos")]
        if let Some(ns_view_addr) =
            crate::components::bots::EmbeddedWkWebView::window_parent_ns_view_addr(window)
        {
            if self.bot_browser.macos_host_ns_view != Some(ns_view_addr) {
                self.bot_browser.macos_host_ns_view = Some(ns_view_addr);
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, _| w.set_host_ns_view_addr(Some(ns_view_addr)));
                }
            }
        }
        let scale_factor = (self.preferences.interface_scale_pct.clamp(50, 300) as f32) / 100.0;
        window.set_rem_size(px(16.0 * scale_factor));

        let current_appearance = window.appearance();
        if self.last_window_appearance != Some(current_appearance) {
            self.last_window_appearance = Some(current_appearance);
        }
        if self.preferences.theme_mode == ThemeMode::System {
            let target_mode = tdesktop_mode_for_window_appearance(current_appearance);
            if self.theme_state.theme_mode != target_mode {
                self.theme_state.theme_mode = target_mode;
                self.sync_theme_and_locale_to_views(cx);
            }
        }
        self.sync_point_and_chat_theme_and_locale();

        let (mut rail_more_open, mut rail_help_open) = {
            let rail = self.apple_sidebar.read(cx);
            (rail.more_menu_open, rail.help_menu_open)
        };
        let global_search_open = self.global_search_modal.is_some();
        let channel_create_open = self.channel_create_dialog.is_some();
        let modal_occluded = self.overlays.login_modal_open
            || self.has_browser_visual_occlusion_overlay(cx)
            || rail_more_open
            || rail_help_open
            || global_search_open
            || channel_create_open;
        let drag_passthrough = cx.has_active_drag() || self.floating_tabs.resizing_window.is_some();
        self.sync_webview_drag_passthrough(drag_passthrough, cx);
        let active_chat_for_floating = self.stage.read(cx).active_chat_id;
        let want_side_panel_browser = !self.overlays.login_modal_open
            && self.active_panel == ActiveWorkspacePanel::Chats
            && self.is_side_panel_browser_visible();
        if self.overlays.login_modal_open {
            if let Some(ref bw) = self.browser_workspace {
                let bw_read = bw.read(cx);
                if bw_read.is_workspace_visible()
                    || !bw_read.is_externally_occluded()
                    || !bw_read.is_side_panel_occluded()
                    || bw_read.is_native_webview_visible()
                    || !bw_read.floating_visible_tab_ids.is_empty()
                {
                    self.ime.clear_preedit();
                    self.bot_browser.ime_preedit_input_gen = None;
                    bw.update(cx, |w, wcx| {
                        w.set_popover_passthrough(false);
                        w.sync_floating_visible_tabs(std::collections::HashSet::new(), true);
                        w.sync_visibility_state(false, true, true, false, wcx);
                        w.set_native_webview_hidden(true);
                    });
                }
            }
        }

        if !self.overlays.login_modal_open && self.active_panel == ActiveWorkspacePanel::Browser {
            let has_shell_blocker = self.has_browser_shell_blocker(cx)
                || rail_more_open
                || rail_help_open
                || global_search_open;
            if !has_shell_blocker {
                if let Some(bw) = self.browser_workspace.clone() {
                    let has_native_claim = bw.read(cx).has_pending_webview_focus_claim();
                    if has_native_claim
                        && bw.update(cx, |w, wcx| w.consume_webview_focus_claim(wcx))
                    {
                        self.ime.clear_preedit();
                        self.bot_browser.ime_preedit_input_gen = None;
                    }
                    let (clear_for_cdp_focus, had_window_flag) = {
                        let bw_read = bw.read(cx);
                        let surf_focused = match bw_read.active_engine {
                            crate::views::browser::BrowserEngineKind::CefEngine => bw_read
                                .cef_surface()
                                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
                            crate::views::browser::BrowserEngineKind::RustCdp => bw_read
                                .cdp_surface()
                                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
                            crate::views::browser::BrowserEngineKind::WkWebView => false,
                        };
                        let newly_focused = !self.bot_browser.last_rendered_cdp_surface_focused
                            || bw_read.last_set_active_input_had_window();
                        let should_clear = surf_focused
                            && bw_read.active_input
                                != crate::views::browser::ActiveBrowserInput::None
                            && newly_focused;
                        (should_clear, bw_read.last_set_active_input_had_window())
                    };
                    if clear_for_cdp_focus {
                        self.ime.clear_preedit();
                        self.bot_browser.ime_preedit_input_gen = None;
                        bw.update(cx, |w, wcx| {
                            w.set_active_input(
                                crate::views::browser::ActiveBrowserInput::None,
                                None,
                                wcx,
                            );
                        });
                    } else if had_window_flag {
                        bw.update(cx, |w, _| {
                            w.clear_last_set_active_input_had_window();
                        });
                    }
                }
            }
        } else if !self.overlays.login_modal_open
            && self.active_panel == ActiveWorkspacePanel::Chats
            && !modal_occluded
            && (want_side_panel_browser
                || !self
                    .floating_tabs
                    .visible_browser_tab_ids_for_chat(active_chat_for_floating)
                    .is_empty())
        {
            if let Some(bw) = self.browser_workspace.clone() {
                let has_native_claim = bw.read(cx).has_pending_webview_focus_claim();
                if has_native_claim
                    && bw.update(cx, |w, wcx| w.consume_webview_focus_claim(wcx))
                {
                    self.blur_all_chats_inline_text_inputs(cx);
                }
            }
        }
        if !self.overlays.login_modal_open
            && self.active_panel == ActiveWorkspacePanel::Chats
            && !modal_occluded
        {
            let _ = self.consume_embedded_miniapp_focus_claims(cx);
        }
        if !self.overlays.login_modal_open
            && self.active_panel == ActiveWorkspacePanel::Chats
            && self.composer.read(cx).is_input_focused
            && self
                .community_workspace
                .as_ref()
                .is_some_and(|cw| cw.read(cx).has_focused_text_input())
        {
            if let Some(cw) = self.community_workspace.clone() {
                cw.update(cx, |w, wcx| w.blur_active_input(wcx));
            }
            self.community_ime_preedit_input_gen = None;
        }

        let vp = window.viewport_size();
        let (vp_w, vp_h) = (f32::from(vp.width), f32::from(vp.height));
        if (vp_w - self.overlays.last_viewport_width).abs() >= 1.0 && vp_w > 0.0 {
            self.overlays.last_viewport_width = vp_w;
            self.app.sync_viewport_size(vp_w, vp_h);
            self.stage.update(cx, |st, _| {
                let _ = st.handle_viewport_resize(vp_w);
            });
            if vp_w < 768.0 {
                let active_sid = self
                    .stage
                    .read(cx)
                    .active_chat_id
                    .map(|id| id.to_string())
                    .unwrap_or_default();
                self.preserve_reading_anchor_on_narrow_resize(
                    vp_w,
                    active_sid,
                    "viewport_resize",
                    0.0,
                );
            }
            if let Some(ref ws) = self.openbot_workspace {
                ws.update(cx, |shell, _| shell.set_window_width(vp_w.round() as u32));
            }
        }
        let effective_vp_w = if vp_w > 0.0 {
            vp_w
        } else {
            self.overlays.last_viewport_width
        };
        let is_narrow_viewport = effective_vp_w
            <= crate::views::app_shell::openbot_shell_layout::OPENBOT_SHELL_NARROW_BREAKPOINT_PX;
        let has_update_notice = matches!(
            self.overlays.updater_state,
            DesktopUpdateState::Available { .. } | DesktopUpdateState::ReadyToRestart { .. }
        );

        self.ensure_openbot_chrome_palette(cx);

        if self.sidebar.read(cx).pending_persist_openbot_width {
            let pref_dir = self.preferences_dir.clone();
            self.sidebar.update(cx, |sb, _| {
                let _ = sb.save_openbot_width_prefs(&pref_dir);
                sb.pending_persist_openbot_width = false;
            });
        }

        {
            let is_authed = self.is_authenticated;
            let my_user_id = is_authed
                .then_some(self.session_sync.user_id)
                .flatten()
                .filter(|&id| id > 0);
            let my_avatar_local_path = is_authed
                .then(|| {
                    self.session_sync
                        .my_avatar_media_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .and_then(crate::views::stage::rich_meta::lookup_local_media_path)
                        .map(|p| p.display().to_string())
                })
                .flatten();
            let apple_sb_dirty = {
                let r = self.nav_rail.read(cx);
                let sb = self.apple_sidebar.read(cx);
                rail_more_open = sb.more_menu_open;
                rail_help_open = sb.help_menu_open;
                let effective_conn = is_authed && r.is_connected;
                sb.account_user_id != my_user_id
                    || sb.account_name != r.account_name
                    || sb.account_initials != r.account_initials
                    || sb.account_avatar_path != my_avatar_local_path
                    || sb.is_connected != effective_conn
                    || sb.is_authenticated != is_authed
                    || sb.narrow_hidden != is_narrow_viewport
                    || sb.has_update_notice != has_update_notice
            };
            if apple_sb_dirty {
                let (acc_name, acc_initials, is_conn) = {
                    let r = self.nav_rail.read(cx);
                    (
                        r.account_name.clone(),
                        r.account_initials.clone(),
                        is_authed && r.is_connected,
                    )
                };
                self.apple_sidebar.update(cx, |sb, scx| {
                    if sb.account_user_id != my_user_id {
                        sb.set_account_user_id(my_user_id);
                    }
                    if sb.account_name != acc_name
                        || sb.account_initials != acc_initials
                        || sb.is_connected != is_conn
                    {
                        sb.set_account_info(acc_name, acc_initials, is_conn);
                    }
                    if sb.account_avatar_path != my_avatar_local_path {
                        sb.set_account_avatar_path(my_avatar_local_path.clone());
                    }
                    if sb.is_authenticated != is_authed {
                        sb.set_authenticated(is_authed, scx);
                    }
                    if sb.narrow_hidden != is_narrow_viewport {
                        sb.set_narrow_hidden(is_narrow_viewport);
                    }
                    if sb.has_update_notice != has_update_notice {
                        sb.set_update_notice(has_update_notice);
                    }
                });
            }
            let contacts_modal_active = self.sidebar.read(cx).is_contacts_modal_open
                || matches!(
                    self.modal_container.read(cx).dialog.kind,
                    Some(ModalDialogKind::Contacts)
                );
            if !contacts_modal_active
                && self.apple_sidebar.read(cx).highlighted_destination
                    == Some(crate::views::apple_sidebar::AppleSidebarSection::Contacts)
            {
                self.sync_apple_sidebar_to_active_panel(cx);
            }
        }

        if !self.overlays.login_modal_open && self.active_panel == ActiveWorkspacePanel::Community {
            let sb_w = self.apple_sidebar.read(cx).effective_width();
            let occluded = self.has_community_visual_occlusion_overlay(cx)
                || rail_more_open
                || rail_help_open
                || global_search_open;
            if let Some(cw) = self.community_workspace.clone() {
                let (has_focused, width_changed) = {
                    let w = cw.read(cx);
                    (
                        w.has_focused_text_input(),
                        (w.host_sidebar_width_px - sb_w).abs() >= 0.5,
                    )
                };
                if occluded && has_focused {
                    if self.community_ime_preedit_input_gen.is_some() {
                        self.ime.clear_preedit();
                        self.community_ime_preedit_input_gen = None;
                    }
                    cw.update(cx, |w, wcx| {
                        w.set_host_sidebar_width(sb_w);
                        w.blur_active_input(wcx);
                    });
                } else if width_changed {
                    cw.update(cx, |w, wcx| {
                        w.set_host_sidebar_width(sb_w);
                        wcx.notify();
                    });
                }
            }
        }

        if let Some(sw) = self.scenes_workspace.clone() {
            if self.active_panel == ActiveWorkspacePanel::Scenes && !self.overlays.login_modal_open {
                let occluded = self.has_browser_visual_occlusion_overlay(cx)
                    || rail_more_open
                    || rail_help_open
                    || global_search_open;
                let pal = self.theme_state.palette;
                let lang = self.active_lang_id().to_string();
                let is_authed = self.is_authenticated;
                let needs_update = {
                    let r = sw.read(cx);
                    r.externally_occluded != occluded
                        || r.is_authenticated != is_authed
                        || r.palette != pal
                        || r.language_id != lang
                };
                if needs_update {
                    let weak_sw = sw.downgrade();
                    window.defer(cx, move |_win, app| {
                        let _ = weak_sw.update(app, |w, wcx| {
                            w.set_authenticated(is_authed);
                            if w.palette != pal {
                                w.set_palette(pal, wcx);
                            }
                            if w.language_id != lang {
                                w.set_language(lang, wcx);
                            }
                            w.set_externally_occluded(occluded, false, wcx);
                        });
                    });
                }
            } else {
                let needs_hide = !sw.read(cx).externally_occluded;
                if needs_hide {
                    let weak_sw = sw.downgrade();
                    window.defer(cx, move |_win, app| {
                        let _ = weak_sw.update(app, |w, wcx| {
                            w.set_externally_occluded(true, false, wcx);
                            w.hide_native_surfaces(wcx);
                        });
                    });
                }
            }
        }

        let cdp_surface_focused =
            !self.overlays.login_modal_open && self.is_browser_cdp_viewport_focused(window, cx);
        if let Some(ref cc) = self.channel_create_dialog {
            let cc_fh = cc.read(cx).focus_handle.clone();
            if !self.overlays.login_modal_open && !cc_fh.is_focused(window) {
                cc_fh.focus(window);
            }
        } else if let Some(ref gs) = self.global_search_modal {
            let gs_fh = gs.read(cx).focus_handle.clone();
            if !self.overlays.login_modal_open && !gs_fh.is_focused(window) {
                gs_fh.focus(window);
            }
        } else if self.active_panel == ActiveWorkspacePanel::Scenes
            && !self.overlays.login_modal_open
            && !self.has_browser_shell_blocker(cx)
            && !rail_more_open
            && !rail_help_open
        {
            if let Some(target_fh) = self
                .scenes_workspace
                .as_ref()
                .map(|sw| sw.read(cx).preferred_focus_handle(cx))
            {
                if !target_fh.is_focused(window) {
                    target_fh.focus(window);
                }
            }
        } else if !self.overlays.login_modal_open
            && !cdp_surface_focused
            && !self.focus_handle.is_focused(window)
        {
            self.focus_handle.focus(window);
        }
        let win_active = window.is_window_active();
        self.sync_miniapps_window_active(win_active, cx);
        let native_owns_keyboard = self.should_native_webview_own_keyboard(cx);
        if !native_owns_keyboard {
            let any_stale_embedded_focus = self
                .all_miniapp_entities()
                .into_iter()
                .any(|ov| ov.read(cx).native_keyboard_focused);
            if any_stale_embedded_focus {
                self.yield_embedded_miniapp_focus_to_host("host_input_focused", cx);
            }
            let focus_transitioned = self.last_native_webview_owned_keyboard
                || !self.last_focus_restore_window_active
                || any_stale_embedded_focus;
            if win_active && focus_transitioned {
                self.restore_native_host_focus(window);
            }
        }
        self.last_native_webview_owned_keyboard = native_owns_keyboard;
        self.last_focus_restore_window_active = win_active;
        self.bot_browser.last_rendered_cdp_surface_focused = cdp_surface_focused;

        self.reconcile_chat_scoped_toasts(cx);
        self.schedule_current_toast_dismiss(cx);
        let pal = self.theme_state.palette;
        let ob = pal.openbot_palette();
        let is_dark_chrome = pal.mode.is_dark();
        let ob_frame = if is_dark_chrome {
            rgb(0x181819)
        } else {
            rgb(0xF3F3F5)
        };
        let ob_canvas = if is_dark_chrome {
            rgb(0x1E1E1F)
        } else {
            ob.bg_canvas()
        };
        let ob_border = if is_dark_chrome {
            rgb(0x272728)
        } else {
            ob.frame_card_border()
        };
        let current_toast = self
            .window_runtime
            .controller
            .current_toast
            .clone()
            .filter(|toast| {
                toast
                    .chat_id
                    .is_none_or(|cid| self.is_chat_visible_for_toast(cid, cx))
            });
        let update_banner = self.render_in_app_update_banner(cx);

        if self.overlays.login_modal_open {
            self.hide_native_full_view_bot_dock_overlay();
        }

        let focus_handle = self.focus_handle.clone();
        let view = cx.entity().clone();
        let ime_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, cx| {
                window.handle_input(
                    &focus_handle,
                    ElementInputHandler::new(bounds, view.clone()),
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let show_conn_banner =
            self.is_authenticated && self.window_runtime.connecting_widget.should_show_banner();
        self.sync_passive_tab_session_mutations(cx);
        let conn_banner_text = self
            .window_runtime
            .connecting_widget
            .localized_status_text(self.active_lang_id());
        if (rail_more_open || rail_help_open) && self.sidebar.read(cx).is_account_popover_open {
            self.sidebar.update(cx, |sb, _| {
                sb.is_account_popover_open = false;
            });
        }
        let (
            contacts_open,
            creation_modal,
            account_popover_open,
            is_apple_compose_mode,
            sidebar_is_closed,
            sidebar_is_compact,
            sidebar_rendered_w,
            sidebar_can_back,
            sidebar_can_forward,
        ) = {
            let sb = self.sidebar.read(cx);
            (
                sb.is_contacts_modal_open,
                sb.active_creation_modal,
                sb.is_account_popover_open,
                pal.is_apple_style() && sb.is_plus_menu_open,
                sb.is_sidebar_closed,
                sb.is_collapsed,
                sb.rendered_sidebar_width(),
                sb.can_navigate_back,
                sb.can_navigate_forward,
            )
        };
        let show_bot_start_bar = !is_apple_compose_mode && self.stage.read(cx).show_bot_start_bar;
        let hide_composer = self.should_hide_composer(cx);
        let in_content_hub = matches!(self.active_panel, ActiveWorkspacePanel::ContentHub(_));
        let is_browser_full_view = self.active_panel == ActiveWorkspacePanel::Browser;
        let in_full_workspace = matches!(
            self.active_panel,
            ActiveWorkspacePanel::Browser
                | ActiveWorkspacePanel::Community
                | ActiveWorkspacePanel::Scenes
                | ActiveWorkspacePanel::OrcaBots
                | ActiveWorkspacePanel::OrcaIde
                | ActiveWorkspacePanel::OpenBot
                | ActiveWorkspacePanel::RemoteComputers
        );
        let show_chat_sidebar = !in_content_hub && !in_full_workspace;
        let want_external_topbar = show_chat_sidebar && !is_narrow_viewport && pal.is_apple_style();
        let want_external_stage_header = want_external_topbar && !is_apple_compose_mode;
        if self.sidebar.read(cx).external_topbar_hosted != want_external_topbar {
            self.sidebar.update(cx, |sb, _| {
                sb.external_topbar_hosted = want_external_topbar;
            });
        }
        if self.stage.read(cx).external_header_hosted != want_external_stage_header {
            self.stage.update(cx, |st, _| {
                st.external_header_hosted = want_external_stage_header;
            });
        }
        let stage_agent_busy = {
            let st = self.stage.read(cx);
            !st.bot_activity_state.is_empty() && !st.bot_activity_state.eq_ignore_ascii_case("idle")
        };
        if self.composer.read(cx).is_agent_busy != stage_agent_busy {
            self.composer.update(cx, |c, _| {
                c.set_agent_busy(stage_agent_busy);
            });
        }
        let publish_review_modal_open = self.is_publish_review_modal_active(cx);
        let bot_identity_edit_modal_open = self.is_bot_identity_edit_modal_active(cx);
        let has_blocking_overlay = contacts_open
            || creation_modal.is_some()
            || self.modal_container.read(cx).is_modal_active()
            || publish_review_modal_open
            || bot_identity_edit_modal_open
            || self.global_search_modal.is_some()
            || self.channel_create_dialog.is_some()
            || self
                .miniapps
                .create_bot_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self.miniapps.pending_miniapp_confirm.is_some()
            || self.miniapps.pending_launch_mode_choice.is_some()
            || self.miniapps.pending_fapp_permission_diff.is_some()
            || self.miniapps.miniapp_tos_modal_open
            || self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self.active_panel != ActiveWorkspacePanel::Chats
            || self.overlays.login_modal_open
            || self.overlays.is_passcode_locked
            || self.overlays.whats_new.open
            || self.usage_dialog.is_some()
            || self.rtc_talk.talk_mode_overlay.is_some()
            || self.overlays.media_viewer_overlay.is_some()
            || self.overlays.iv_viewer_overlay.is_some()
            || self.overlays.computer_overlay.is_some()
            || self.has_active_modal_miniapp_overlay(cx);
        self.sync_compose_state_to_composer(false, cx);
        self.drain_and_handle_openbot_inspector_action(cx);
        let bot_fusion_strip = if show_chat_sidebar && !hide_composer && !is_apple_compose_mode {
            self.render_bot_fusion_composer_strip(cx)
        } else {
            None
        };
        let wiring = crate::views::app_shell::openbot_shell_layout::default_openbot_shell_wiring();
        let preliminary_use_unified = wiring.use_unified_openbot_side_panel
            && show_chat_sidebar
            && !is_apple_compose_mode
            && pal.is_apple_style();
        if preliminary_use_unified {
            self.reconcile_unified_side_panel_sync(cx);
        } else if self.inspector.read(cx).embedded_in_side_panel {
            self.inspector.update(cx, |insp, _| {
                insp.embedded_in_side_panel = false;
            });
        }
        let settings_target = self.side_panel_settings_target(cx);
        let stage_window_glass = self.stage.read(cx).window_glass;
        let rail_w_for_frame = self.apple_sidebar.read(cx).effective_width();
        let legacy_comp_open =
            self.bot_fusion.companion_open && self.stage.read(cx).active_fabushi_bot.is_some();
        let legacy_insp_open =
            self.inspector.read(cx).is_open && !self.inspector.read(cx).floating_card_mode;
        let effective_vp_h = if vp_h > 0.0 { vp_h } else { 800.0 };
        let frame_input = crate::views::app_shell::openbot_shell_layout::OpenBotShellFrameInput {
            viewport_w: effective_vp_w,
            viewport_h: effective_vp_h,
            active_panel: self.active_panel,
            palette: pal,
            wiring,
            rail_width_px: rail_w_for_frame,
            sidebar_closed: sidebar_is_closed,
            sidebar_width_px: sidebar_rendered_w,
            is_apple_compose_mode,
            unified_side_panel_open: self.is_unified_side_panel_open(),
            unified_side_panel_maximized: self.bot_fusion.side_panel.state.maximized,
            unified_side_panel_width_px: self.bot_fusion.side_panel.state.width_px,
            unified_settings_visible: self.bot_fusion.side_panel.is_settings_visible(),
            legacy_companion_open: legacy_comp_open,
            legacy_inspector_open: legacy_insp_open,
            settings_target,
            window_glass: stage_window_glass,
            composer_height_px: 64.0,
            server_rail_width_px: 0.0,
        };
        let shell_frame =
            crate::views::app_shell::openbot_shell_layout::compute_openbot_shell_frame_layout(
                &frame_input,
            );
        let footer_audit =
            crate::views::app_shell::openbot_shell_layout::compute_shell_account_footer_audit(
                self.apple_sidebar.read(cx),
                self.sidebar.read(cx),
            );
        if footer_audit.has_duplicate_account_footer && !shell_frame.narrow_viewport {
            self.sidebar.update(cx, |sb, _| {
                crate::views::app_shell::openbot_shell_layout::configure_openbot_sidebar_for_shell(
                    sb, wiring,
                );
            });
        }
        let use_unified_openbot_side_panel = shell_frame.right_drawer.use_unified_side_panel;
        let effective_sidebar_hidden = sidebar_is_closed || shell_frame.sidebar_auto_hidden;
        let effective_sidebar_compact =
            (sidebar_is_compact || shell_frame.sidebar_auto_compact) && !effective_sidebar_hidden;
        let effective_sidebar_w = shell_frame.sidebar_rect.width;
        {
            let desired_override = if !effective_sidebar_hidden
                && show_chat_sidebar
                && (effective_sidebar_w - sidebar_rendered_w).abs() > 0.5
            {
                Some(effective_sidebar_w)
            } else {
                None
            };
            let sb_r = self.sidebar.read(cx);
            let need_sb_sync = sb_r.adaptive_compact_override != shell_frame.sidebar_auto_compact
                || match (sb_r.adaptive_width_override, desired_override) {
                    (Some(a), Some(b)) => (a - b).abs() > 0.5,
                    (None, None) => false,
                    _ => true,
                };
            if need_sb_sync {
                self.sidebar.update(cx, |sb, _| {
                    sb.adaptive_width_override = desired_override;
                    sb.adaptive_compact_override = shell_frame.sidebar_auto_compact;
                });
            }
        }
        let canvas_card_w = shell_frame.canvas_card_rect.width;
        let workspace_avail_px = if shell_frame.workspace_avail_px > 0.0 {
            shell_frame.workspace_avail_px
        } else {
            800.0
        };
        let panel_height_px = shell_frame.canvas_card_rect.height.max(260.0);
        let unified_maximized = shell_frame.right_drawer.unified_maximized;
        let full_view_showing_bot =
            unified_maximized && self.bot_fusion.side_panel.full_view_showing_bot;
        let show_chat_pane = !unified_maximized || full_view_showing_bot;
        let show_side_panel_pane = use_unified_openbot_side_panel && !full_view_showing_bot;
        let active_side_panel_w = shell_frame.side_panel_rect.width;
        let right_panel_slot_w = if unified_maximized {
            workspace_avail_px
        } else {
            active_side_panel_w
        };
        let audio_bar_visible = self.audio_player_bar.read(cx).is_visible;
        let want_compact_stage = unified_maximized
            && !full_view_showing_bot
            && self.bot_fusion.side_panel.full_view_bot_dock_mode
                == crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode::ExpandedChat;
        let host_top_chrome_stage_avatar = {
            let st_r = self.stage.read(cx);
            shell_frame.top_chrome_visible
                && !is_browser_full_view
                && want_external_stage_header
                && !unified_maximized
                && show_chat_pane
                && !audio_bar_visible
                && st_r.active_chat_id.is_some()
                && !(st_r.select_mode_active || !st_r.selected_message_ids.is_empty())
                && !want_compact_stage
                && self.active_panel == ActiveWorkspacePanel::Chats
                && shell_frame.stage_column_rect.width >= 160.0
        };
        {
            let st_r = self.stage.read(cx);
            let need_stage_sync = (st_r.active_side_panel_width_px - active_side_panel_w).abs()
                > 0.5
                || st_r.compact_floating_overlay != want_compact_stage
                || st_r.top_chrome_avatar_hosted != host_top_chrome_stage_avatar;
            let cmp_vis =
                (st_r.is_bot_chat || st_r.active_fabushi_bot.is_some()) && !st_r.is_group_chat;
            let cmp_open = st_r.model_picker_open;
            let cmp_side_chat = st_r.active_thread_label().map(str::to_string);
            let cmp_ctx_usage = if cmp_vis {
                st_r.context_usage.clone()
            } else {
                None
            };
            let cmp_ctx_open = cmp_vis && st_r.context_popover_open;
            let cmp_r = self.composer.read(cx);
            let need_cmp_sync = cmp_r.model_selector_visible != cmp_vis
                || cmp_r.model_picker_open != cmp_open
                || cmp_r.side_chat_title_placeholder != cmp_side_chat
                || cmp_r.context_usage != cmp_ctx_usage
                || cmp_r.context_popover_open != cmp_ctx_open;
            if need_stage_sync {
                self.stage.update(cx, |st, _| {
                    st.active_side_panel_width_px = active_side_panel_w;
                    st.compact_floating_overlay = want_compact_stage;
                    st.top_chrome_avatar_hosted = host_top_chrome_stage_avatar;
                });
            }
            if need_cmp_sync {
                self.composer.update(cx, |c, ccx| {
                    let was_compacting = c.context_usage.as_ref().is_some_and(|u| u.compacting);
                    let was_done = c.context_usage.as_ref().and_then(|u| u.compaction_status)
                        == Some(gpui_telegram_agent::ContextCompactionStatus::Completed);
                    c.model_selector_visible = cmp_vis;
                    c.model_picker_open = cmp_open;
                    c.set_side_chat_placeholder(cmp_side_chat);
                    c.set_context_usage(cmp_ctx_usage, cmp_ctx_open);
                    let now_compacting = c.context_usage.as_ref().is_some_and(|u| u.compacting);
                    let now_done = c.context_usage.as_ref().and_then(|u| u.compaction_status)
                        == Some(gpui_telegram_agent::ContextCompactionStatus::Completed);
                    if (now_compacting && !was_compacting) || (now_done && !was_done) {
                        c.start_compaction_animation(ccx);
                    }
                });
            }
        }
        let show_floating_profile_card = !is_apple_compose_mode
            && show_chat_pane
            && self.stage.read(cx).profile_popover_open
            && self.inspector.read(cx).floating_card_mode
            && self.inspector.read(cx).is_open;
        let show_bot_identity_edit_modal = bot_identity_edit_modal_open;
        let chat_col_w = if full_view_showing_bot {
            workspace_avail_px
        } else if shell_frame.stage_column_rect.width > 0.0 {
            shell_frame.stage_column_rect.width
        } else {
            self.stage.read(cx).effective_stage_width()
        };
        let chat_col_h = if shell_frame.stage_column_rect.height > 0.0 {
            shell_frame.stage_column_rect.height
        } else {
            panel_height_px
        };
        if show_chat_pane && !is_apple_compose_mode {
            self.floating_tabs
                .clamp_windows_to_viewport(chat_col_w, chat_col_h);
        }
        let profile_motion_frame = self
            .bot_fusion
            .profile_card_motion
            .compute_frame_for_viewport(
                chat_col_w,
                chat_col_h,
                !hide_composer,
                std::time::Instant::now(),
            );
        {
            let insp_r = self.inspector.read(cx);
            if (insp_r.floating_card_width_px - profile_motion_frame.card_width_px).abs() > 0.5
                || (insp_r.floating_card_height_px - profile_motion_frame.card_height_px).abs()
                    > 0.5
                || insp_r.floating_card_compact != profile_motion_frame.compact_card
            {
                self.inspector.update(cx, |insp, _| {
                    insp.floating_card_width_px = profile_motion_frame.card_width_px;
                    insp.floating_card_height_px = profile_motion_frame.card_height_px;
                    insp.floating_card_compact = profile_motion_frame.compact_card;
                });
            }
        }
        if self.bot_fusion.profile_card_motion.is_animating() {
            let entity_id = cx.entity_id();
            window.on_next_frame(move |_, app| {
                app.notify(entity_id);
            });
        }
        let occ_ctx_for_sheet = self.build_native_occlusion_context(effective_vp_h, false, cx);
        let legacy_modal_sheet_open = !occ_ctx_for_sheet.has_full_window_modal
            && !self.miniapps.is_miniapp_minimized
            && self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
                let r = ov.read(cx);
                r.presentation_mode
                    == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    && r.is_open
            });
        let occ_ctx_with_sheet_owned = legacy_modal_sheet_open.then(|| {
            let mut ctx = occ_ctx_for_sheet.clone();
            ctx.has_full_window_modal = true;
            ctx
        });
        let occ_ctx_with_sheet = occ_ctx_with_sheet_owned
            .as_ref()
            .unwrap_or(&occ_ctx_for_sheet);
        let side_panel_rect = crate::views::app_shell::webview_occlusion::WindowRectPx::from_xywh(
            shell_frame.side_panel_rect.x,
            shell_frame.side_panel_rect.y,
            shell_frame.side_panel_rect.width,
            shell_frame.side_panel_rect.height,
        );
        let side_panel_rect_opt = side_panel_rect.is_valid().then_some(side_panel_rect);
        let chat_col_rect = crate::views::app_shell::webview_occlusion::WindowRectPx::from_xywh(
            shell_frame.stage_column_rect.x,
            shell_frame.stage_column_rect.y,
            shell_frame.stage_column_rect.width,
            shell_frame.stage_column_rect.height,
        );
        let chat_col_rect_opt = chat_col_rect.is_valid().then_some(chat_col_rect);
        let full_browser_rect =
            crate::views::app_shell::webview_occlusion::WindowRectPx::from_xywh(
                shell_frame.canvas_card_rect.x,
                shell_frame.canvas_card_rect.y,
                shell_frame.canvas_card_rect.width,
                shell_frame.canvas_card_rect.height,
            );
        let full_browser_rect_opt = full_browser_rect.is_valid().then_some(full_browser_rect);

        let full_browser_decision =
            occ_ctx_with_sheet.evaluate_for_surface(full_browser_rect_opt, false, false);
        let side_browser_decision =
            occ_ctx_with_sheet.evaluate_for_surface(side_panel_rect_opt, true, false);
        let mut visible_floating_browser_tabs = std::collections::HashSet::new();
        let mut any_floating_browser_passthrough = false;
        if self.active_panel == ActiveWorkspacePanel::Chats {
            if let Some(active_cid) = active_chat_for_floating {
                for fw in self.floating_tabs.windows_for_chat(active_cid) {
                    if fw.collapsed {
                        continue;
                    }
                    if let FloatingTabContent::BrowserTab { ref tab_id, .. } = fw.content {
                        let win_rect = chat_col_rect_opt.map(|c| {
                            crate::views::app_shell::webview_occlusion::WindowRectPx::from_xywh(
                                c.x + fw.pos_x,
                                c.y + fw.pos_y,
                                fw.width,
                                fw.height,
                            )
                        });
                        let dec = occ_ctx_with_sheet.evaluate_for_surface(win_rect, false, true);
                        if !dec.visually_occluded {
                            visible_floating_browser_tabs.insert(tab_id.clone());
                            if dec.popover_dismiss_passthrough {
                                any_floating_browser_passthrough = true;
                            }
                        }
                    }
                }
            }
        }
        let want_browser_visible = self.active_panel == ActiveWorkspacePanel::Browser;
        let browser_occluded =
            full_browser_decision.visually_occluded || !want_browser_visible;
        let side_browser_occluded = side_browser_decision.visually_occluded;
        let browser_popover_passthrough = (!browser_occluded
            && full_browser_decision.popover_dismiss_passthrough)
            || (want_side_panel_browser
                && !side_browser_occluded
                && side_browser_decision.popover_dismiss_passthrough)
            || any_floating_browser_passthrough;
        if let Some(ref bw) = self.browser_workspace {
            let bw_read = bw.read(cx);
            let should_hide_native =
                browser_occluded && (!want_side_panel_browser || side_browser_occluded);
            let entering_occlusion_or_leaving =
                (!want_browser_visible && bw_read.is_workspace_visible())
                    || (browser_occluded && !bw_read.is_externally_occluded())
                    || (browser_occluded
                        && bw_read.active_input
                            != crate::views::browser::ActiveBrowserInput::None);
            let needs_fabushi_sync = match (&bw_read.local_fabushi, &self.bot_browser.local_fabushi)
            {
                (Some(cur), Some(host)) => !Arc::ptr_eq(cur, host),
                (None, Some(_)) => true,
                _ => false,
            };
            let needs_side_panel_sync = bw_read.is_side_panel_preview_active()
                != want_side_panel_browser
                || bw_read.is_side_panel_occluded() != side_browser_occluded;
            let needs_floating_sync =
                bw_read.floating_visible_tab_ids != visible_floating_browser_tabs;
            let needs_popover_pass_sync =
                bw_read.popover_passthrough != browser_popover_passthrough;
            if bw_read.is_externally_occluded() != browser_occluded
                || bw_read.is_workspace_visible() != want_browser_visible
                || (should_hide_native && bw_read.is_native_webview_visible())
                || entering_occlusion_or_leaving
                || needs_fabushi_sync
                || needs_side_panel_sync
                || needs_floating_sync
                || needs_popover_pass_sync
            {
                if entering_occlusion_or_leaving {
                    self.ime.clear_preedit();
                    self.bot_browser.ime_preedit_input_gen = None;
                }
                let fabushi_opt = self.bot_browser.local_fabushi.clone();
                let floating_tabs_set = visible_floating_browser_tabs;
                let full_modal = occ_ctx_with_sheet.has_full_window_modal;
                bw.update(cx, |w, wcx| {
                    if let Some(host) = fabushi_opt {
                        w.set_local_fabushi(host);
                    }
                    if entering_occlusion_or_leaving
                        && w.active_input != crate::views::browser::ActiveBrowserInput::None
                    {
                        w.set_active_input(
                            crate::views::browser::ActiveBrowserInput::None,
                            None,
                            wcx,
                        );
                    }
                    w.set_popover_passthrough(browser_popover_passthrough);
                    w.sync_floating_visible_tabs(floating_tabs_set, full_modal);
                    w.sync_visibility_state(
                        want_browser_visible,
                        browser_occluded,
                        side_browser_occluded,
                        want_side_panel_browser,
                        wcx,
                    );
                    if should_hide_native {
                        w.set_native_webview_hidden(true);
                    }
                });
            }
        }
        let chat_floating_windows: Vec<AnyElement> =
            if show_chat_pane && !is_apple_compose_mode {
                if let Some(active_cid) = active_chat_for_floating {
                    self.render_chat_floating_windows(
                        active_cid,
                        &occ_ctx_with_sheet,
                        chat_col_rect_opt,
                        &pal,
                        cx,
                    )
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
        let mount_side_panel_now = show_chat_sidebar
            && show_side_panel_pane
            && shell_frame.right_drawer.mount_unified_side_panel
            && !full_view_showing_bot;
        let native_bot_dock_occluded = occ_ctx_with_sheet.has_full_window_modal
            || occ_ctx_with_sheet.side_panel_dropdown_open
            || side_browser_decision.visually_occluded;
        if !mount_side_panel_now || !unified_maximized {
            self.hide_native_full_view_bot_dock_overlay();
        }
        let floating_dock_host =
            crate::views::app_shell::shell_floating_dock::resolve_floating_dock_host_surface(
                show_chat_sidebar,
                show_side_panel_pane,
                mount_side_panel_now,
                show_chat_pane,
            );
        let unified_side_panel = (shell_frame.right_drawer.mount_unified_side_panel
            && !full_view_showing_bot)
            .then(|| {
                self.render_unified_openbot_side_panel_with_occlusion(
                    &pal,
                    workspace_avail_px,
                    active_side_panel_w,
                    unified_maximized,
                    panel_height_px,
                    native_bot_dock_occluded || !mount_side_panel_now,
                    floating_dock_host
                        == crate::views::app_shell::shell_floating_dock::FloatingDockHostSurface::UnifiedSidePanel,
                    cx,
                )
            });
        let floating_dock_in_chat_col = (floating_dock_host
            == crate::views::app_shell::shell_floating_dock::FloatingDockHostSurface::ChatColumn)
            .then(|| {
                let metrics =
                    crate::views::app_shell::shell_floating_dock::compute_floating_dock_layout_metrics(
                        chat_col_w,
                        false,
                    );
                self.render_global_floating_dock_overlay_in_host(metrics, cx)
            })
            .flatten();
        let floating_dock_in_workspace_card = (floating_dock_host
            == crate::views::app_shell::shell_floating_dock::FloatingDockHostSurface::WorkspaceCard)
            .then(|| {
                let metrics =
                    crate::views::app_shell::shell_floating_dock::compute_floating_dock_layout_metrics(
                        canvas_card_w,
                        false,
                    );
                self.render_global_floating_dock_overlay_in_host(metrics, cx)
            })
            .flatten();
        let bot_companion_panel = shell_frame
            .right_drawer
            .mount_legacy_companion_panel
            .then(|| self.render_bot_companion_sidepanel(cx));
        let right_panel_slot_open = want_external_stage_header && right_panel_slot_w > 0.0;

        let workspace_card = div()
            .id("app-shell-workspace-card")
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .overflow_hidden()
            .bg(if is_browser_full_view {
                ob_frame
            } else {
                ob_canvas
            })
            .when(!shell_frame.narrow_viewport && !is_browser_full_view, |el| {
                el.rounded(px(shell_frame.workspace_card_radius_px))
                    .border_1()
                    .border_color(ob_border)
            })
            .when(in_content_hub, |el| {
                el.child(
                    div()
                        .id("app-shell-content-hub-slot")
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .overflow_hidden()
                        .child(self.content_hub.clone()),
                )
            })
            .when(self.active_panel == ActiveWorkspacePanel::Browser, |row| {
                if let Some(ref bw) = self.browser_workspace {
                    row.child(
                        div()
                            .id("app-shell-browser-slot")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .overflow_hidden()
                            .child(bw.clone()),
                    )
                } else {
                    row
                }
            })
            .when(self.active_panel == ActiveWorkspacePanel::Community, |row| {
                if let Some(ref cw) = self.community_workspace {
                    row.child(
                        div()
                            .id("app-shell-community-slot")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(cw.clone()),
                    )
                } else {
                    row
                }
            })
            .when(self.active_panel == ActiveWorkspacePanel::Scenes, |row| {
                if let Some(ref sw) = self.scenes_workspace {
                    row.child(
                        div()
                            .id("app-shell-scenes-slot")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(sw.clone()),
                    )
                } else {
                    row
                }
            })
            .when(self.active_panel == ActiveWorkspacePanel::OpenBot, |row| {
                row.child(
                    div()
                        .id("app-shell-openbot-slot")
                        .flex_1()
                        .size_full()
                        .min_h(px(0.0))
                        .min_w(px(0.0))
                        .flex()
                        .overflow_hidden()
                        .when_some(self.openbot_workspace.clone(), |slot, ws| {
                            slot.child(div().flex_1().size_full().child(ws))
                        }),
                )
            })
            .when(self.active_panel == ActiveWorkspacePanel::RemoteComputers, |row| {
                let comp = self.settings_router.update(cx, |sr, scx| {
                    sr.standalone_computers_mode = true;
                    sr.settings_section = SettingsSectionType::Computers;
                    let c = sr.ensure_computers(scx);
                    if !c.read(scx).standalone_mode {
                        c.update(scx, |view, _| {
                            view.standalone_mode = true;
                        });
                    }
                    c
                });
                row.child(
                    div()
                        .id("app-shell-remote-computers-slot")
                        .flex_1()
                        .size_full()
                        .min_h(px(0.0))
                        .min_w(px(0.0))
                        .flex()
                        .overflow_hidden()
                        .child(comp),
                )
            })
            .when(show_chat_sidebar, |row| {
                row.when(!effective_sidebar_hidden, |r| r.child(self.sidebar.clone()))
                    .when(show_chat_pane, |r| {
                        let is_dark_shell = pal.mode.is_dark();
                        let card_surface_bg: Rgba = if is_dark_shell {
                            rgb(0x1C1C1E).into()
                        } else {
                            rgb(0xFFFFFF).into()
                        };
                        let card_border_col: Rgba = if is_dark_shell {
                            Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.09 }
                        } else {
                            Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.08 }
                        };
                        let show_closing_card_ghost = !show_floating_profile_card
                            && !is_apple_compose_mode
                            && show_chat_pane
                            && profile_motion_frame.phase
                                == crate::views::app_shell::shell_bot_fusion::ProfileCardMotionPhase::Closing;
                        let flying_avatar_el = (!is_apple_compose_mode
                            && show_chat_pane
                            && !host_top_chrome_stage_avatar
                            && profile_motion_frame.show_flying_avatar)
                            .then(|| {
                                self.bot_fusion
                                    .profile_card_motion
                                    .avatar_snapshot
                                    .as_ref()
                                    .map(|snap| {
                                        let sz = profile_motion_frame.avatar_size_px;
                                        let left_x =
                                            profile_motion_frame.avatar_center_x - sz * 0.5;
                                        let top_y = profile_motion_frame.avatar_top_y;
                                        div()
                                            .id("muse-floating-avatar-flight")
                                            .absolute()
                                            .left(px(left_x))
                                            .top(px(top_y))
                                            .w(px(sz))
                                            .h(px(sz))
                                            .child(self.render_flying_profile_avatar(
                                                snap, sz, &pal,
                                            ))
                                    })
                            })
                            .flatten();

                        let chat_drop_border = rgb(pal.accent);
                        r.child(
                            div()
                                .id("app-shell-chat-column")
                                .relative()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.0))
                                .h_full()
                                .overflow_hidden()
                                .bg(ob_canvas)
                                .on_drag_move::<TabDragPayload>(cx.listener(
                                    |this, ev: &DragMoveEvent<TabDragPayload>, _, _| {
                                        let lx = f32::from(ev.event.position.x - ev.bounds.origin.x);
                                        let ly = f32::from(ev.event.position.y - ev.bounds.origin.y);
                                        let cw = f32::from(ev.bounds.size.width);
                                        let ch = f32::from(ev.bounds.size.height);
                                        this.floating_tabs.last_chat_drop_local_pos =
                                            Some((lx, ly, cw, ch));
                                    },
                                ))
                                .drag_over::<TabDragPayload>(move |s, _, _, _| {
                                    s.border_2().border_color(chat_drop_border)
                                })
                                .on_drop(cx.listener(|this, payload: &TabDragPayload, _, cx| {
                                    let target_cid = this
                                        .stage
                                        .read(cx)
                                        .active_chat_id
                                        .or_else(|| this.sidebar.read(cx).active_chat_id);
                                    let drop_pos =
                                        this.floating_tabs.last_chat_drop_local_pos.take();
                                    if let Some(cid) = target_cid {
                                        this.handle_drop_tab_to_chat(
                                            payload.clone(),
                                            cid,
                                            drop_pos,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    div()
                                        .id("app-shell-stage-slot")
                                        .relative()
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .child(if is_apple_compose_mode {
                                            self.render_apple_compose_stage(cx)
                                        } else {
                                            self.stage.clone().into_any_element()
                                        })
                                        .when(!has_blocking_overlay, |el| {
                                            el.when_some(current_toast.clone(), |el, toast| {
                                                let bottom_gap = if show_bot_start_bar {
                                                    pal.scaled_px(68.0)
                                                        .max(52.0 + pal.scaled_px(16.0))
                                                } else {
                                                    pal.scaled_px(16.0)
                                                };
                                                el.child(self.render_toast_banner_slot(
                                                    toast.text,
                                                    bottom_gap,
                                                    pal,
                                                    cx,
                                                ))
                                            })
                                        }),
                                )
                                .when_some(bot_fusion_strip, |el, strip| el.child(strip))
                                .when(!hide_composer, |el| {
                                    let show_go_tray = self.session_go_limit_tray.read(cx).visible;
                                    let show_free_panel =
                                        self.session_free_limit_panel.read(cx).is_limited();
                                    el.when(show_go_tray || show_free_panel, |col| {
                                        col.child(
                                            div()
                                                .id("composer-limit-tray-host")
                                                .w_full()
                                                .px(px(14.0))
                                                .pb(px(6.0))
                                                .flex()
                                                .flex_col()
                                                .gap(px(6.0))
                                                .when(show_go_tray, |tray_box| {
                                                    tray_box
                                                        .child(self.session_go_limit_tray.clone())
                                                })
                                                .when(show_free_panel, |tray_box| {
                                                    tray_box.child(
                                                        self.session_free_limit_panel.clone(),
                                                    )
                                                }),
                                        )
                                    })
                                    .child(self.composer.clone())
                                })
                                .children(chat_floating_windows)
                                .when(show_floating_profile_card, |el| {
                                    let edge = profile_motion_frame.edge_inset_px;
                                    let card_w = profile_motion_frame.card_width_px;
                                    let card_h = profile_motion_frame.card_height_px;
                                    let right_px = edge - profile_motion_frame.card_slide_x;
                                    // Never wrap `self.inspector` (a full `Entity` subtree) inside
                                    // `deferred(...)`: GPUI 0.2.2 aborts on any nested `deferred()`
                                    // inside a deferred draw, and non-deferred root modals (avatar
                                    // editor, settings, contacts) must paint above this card.
                                    let profile_card = div()
                                        .id("muse-floating-profile-card")
                                        .absolute()
                                        .top(px(edge))
                                        .h(px(card_h))
                                        .right(px(right_px))
                                        .w(px(card_w))
                                        .rounded(px(18.0))
                                        .bg(card_surface_bg)
                                        .border_1()
                                        .border_color(card_border_col)
                                        .shadow(pal.popover_shadows())
                                        .opacity(profile_motion_frame.card_opacity)
                                        .overflow_hidden()
                                        .occlude()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .flex()
                                        .flex_col()
                                        .child(self.inspector.clone());
                                    el.child(
                                        div()
                                            .id("muse-floating-profile-backdrop")
                                            .absolute()
                                            .inset_0()
                                            .bg(Rgba {
                                                r: 0.0,
                                                g: 0.0,
                                                b: 0.0,
                                                a: (if is_dark_shell { 0.14 } else { 0.04 })
                                                    * profile_motion_frame.card_opacity,
                                            })
                                            .occlude()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.set_floating_profile_card_open(false, cx);
                                                }),
                                            )
                                            .child(profile_card),
                                    )
                                })
                                .when(show_closing_card_ghost, |el| {
                                    let edge = profile_motion_frame.edge_inset_px;
                                    let card_w = profile_motion_frame.card_width_px;
                                    let card_h = profile_motion_frame.card_height_px;
                                    let right_px = edge - profile_motion_frame.card_slide_x;
                                    el.child(
                                        div()
                                            .id("muse-floating-profile-closing-ghost")
                                            .absolute()
                                            .top(px(edge))
                                            .h(px(card_h))
                                            .right(px(right_px))
                                            .w(px(card_w))
                                            .rounded(px(18.0))
                                            .bg(card_surface_bg)
                                            .border_1()
                                            .border_color(card_border_col)
                                            .shadow(pal.popover_shadows())
                                            .opacity(profile_motion_frame.card_opacity),
                                    )
                                })
                                .when_some(flying_avatar_el, |el, av| el.child(av))
                                .when_some(floating_dock_in_chat_col, |el, dock_ov| el.child(dock_ov))
                                .into_any_element(),
                        )
                    })
                    .when(show_side_panel_pane, |r| {
                        r.when_some(unified_side_panel, |r2, panel| r2.child(panel))
                    })
                    .when(
                        show_chat_pane
                            && !show_side_panel_pane
                            && use_unified_openbot_side_panel
                            && cx.has_active_drag()
                            && !self.floating_tabs.windows.is_empty(),
                        |r| {
                            let dock_border = rgb(pal.accent);
                            let dock_tint =
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14);
                            let dock_lang = self.active_lang_id().to_string();
                            let dock_label = tr_str(&dock_lang, "停靠回标签页", "Dock to tabs");
                            r.child(
                                div()
                                    .id("app-shell-collapsed-sidepanel-dock-zone")
                                    .w(px(64.0))
                                    .h_full()
                                    .flex_shrink_0()
                                    .border_l_1()
                                    .border_color(ob_border)
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.05))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.0))
                                    .px(px(6.0))
                                    .drag_over::<TabDragPayload>(
                                        move |style, payload: &TabDragPayload, _, _| {
                                            if matches!(
                                                payload.source,
                                                TabDragSource::FloatingWindow { .. }
                                            ) {
                                                style
                                                    .bg(dock_tint)
                                                    .border_2()
                                                    .border_color(dock_border)
                                            } else {
                                                style
                                            }
                                        },
                                    )
                                    .on_drop::<TabDragPayload>(cx.listener(
                                        |this, payload: &TabDragPayload, _, cx| {
                                            this.handle_drop_tab_to_side_panel(
                                                payload.clone(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_center()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(dock_border)
                                            .child(dock_label),
                                    ),
                            )
                        },
                    )
                    .when(!use_unified_openbot_side_panel, |r| {
                        r.when_some(bot_companion_panel, |r2, panel| r2.child(panel))
                            .when(!is_apple_compose_mode && !show_floating_profile_card, |el| {
                                el.child(self.inspector.clone())
                            })
                    })
            })
            .when_some(floating_dock_in_workspace_card, |el, dock_ov| {
                el.child(dock_ov)
            });

        div()
            .id("app-shell-authenticated-root")
            .track_focus(&self.focus_handle)
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.yield_embedded_miniapp_focus_to_host("host_mouse_down", cx);
                let keep_scenes_native_focus = this.active_panel == ActiveWorkspacePanel::Scenes
                    && this.should_native_webview_own_keyboard(cx);
                if !keep_scenes_native_focus {
                    this.restore_native_host_focus(window);
                }
            }))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let mut changed = false;
                let mouse_x = f32::from(ev.position.x);
                if this.sidebar.read(cx).is_resizing {
                    use crate::views::app_shell::shell_bot_fusion::{
                        SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, THREE_COL_STAGE_MIN_WIDTH_PX,
                    };
                    use crate::views::chat_sidebar::{
                        OPENBOT_SIDEBAR_COMPACT_WIDTH, OPENBOT_SIDEBAR_MAX_WIDTH,
                    };
                    let right_open = this.is_unified_side_panel_open();
                    let right_maxed = this.bot_fusion.side_panel.state.maximized;
                    let safe_canvas_w = if canvas_card_w.is_finite() && canvas_card_w > 0.0 {
                        canvas_card_w
                    } else {
                        1200.0
                    };
                    let max_sb_w = if right_open && !right_maxed {
                        (safe_canvas_w
                            - THREE_COL_STAGE_MIN_WIDTH_PX
                            - SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX)
                            .clamp(OPENBOT_SIDEBAR_COMPACT_WIDTH, OPENBOT_SIDEBAR_MAX_WIDTH)
                    } else if right_open && right_maxed {
                        (safe_canvas_w - SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX)
                            .clamp(OPENBOT_SIDEBAR_COMPACT_WIDTH, OPENBOT_SIDEBAR_MAX_WIDTH)
                    } else {
                        (safe_canvas_w - THREE_COL_STAGE_MIN_WIDTH_PX)
                            .clamp(OPENBOT_SIDEBAR_COMPACT_WIDTH, OPENBOT_SIDEBAR_MAX_WIDTH)
                    };
                    let mut new_sb_w_opt = None;
                    this.sidebar.update(cx, |sb, scx| {
                        if let Some(start_x) = sb.resize_drag_start_x {
                            let dx = mouse_x - start_x;
                            let candidate = (sb.resize_start_width + dx).min(max_sb_w);
                            if sb.has_leading_app_sidebar && sb.palette.is_apple_style() {
                                sb.apply_openbot_drag_width(candidate);
                                new_sb_w_opt = Some(sb.rendered_sidebar_width());
                            } else {
                                sb.set_width(candidate);
                                new_sb_w_opt = Some(sb.width);
                            }
                            scx.notify();
                        }
                    });
                    if let Some(new_sb_w) = new_sb_w_opt {
                        if right_open && !right_maxed {
                            let rem_for_stage_and_right = (safe_canvas_w - new_sb_w).max(0.0);
                            if rem_for_stage_and_right - this.bot_fusion.side_panel.state.width_px
                                < THREE_COL_STAGE_MIN_WIDTH_PX
                            {
                                let yielded_right = (rem_for_stage_and_right
                                    - THREE_COL_STAGE_MIN_WIDTH_PX)
                                    .max(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX);
                                this.bot_fusion.side_panel.state.width_px = yielded_right;
                            }
                        }
                        changed = true;
                    }
                }
                let mut tab_layout_changed = false;
                if this.bot_fusion.side_panel.is_resizing_width {
                    if let Some(outcome) = this
                        .bot_fusion
                        .side_panel
                        .apply_width_drag(mouse_x, workspace_avail_px)
                    {
                        if outcome
                            == crate::views::app_shell::shell_bot_fusion::SidePanelWidthDragOutcome::EnteredFullView
                        {
                            this.cancel_floating_profile_card_immediately(cx);
                            if this.is_side_panel_browser_visible() {
                                this.notify_browser_surface_view_transition(cx);
                            }
                            this.sync_unified_side_panel_flags(cx);
                        }
                        changed = true;
                        tab_layout_changed = true;
                    }
                }
                if this.bot_fusion.side_panel.is_resizing_split {
                    if let Some(start_y) = this.bot_fusion.side_panel.split_drag_start_y {
                        let delta_y = f32::from(ev.position.y) - start_y;
                        let raw_share = this.bot_fusion.side_panel.split_start_share
                            - (delta_y as f64 / 520.0);
                        if raw_share.is_finite() {
                            this.bot_fusion.side_panel.state.lower_share =
                                raw_share.clamp(0.22, 0.72);
                            changed = true;
                            tab_layout_changed = true;
                        }
                    }
                }
                if let Some(resizing) = this.floating_tabs.resizing_window.clone() {
                    let dx = mouse_x - resizing.start_mouse_x;
                    let dy = f32::from(ev.position.y) - resizing.start_mouse_y;
                    if this.floating_tabs.resize_window(
                        &resizing.window_id,
                        resizing.start_width + dx,
                        resizing.start_height + dy,
                    ) {
                        changed = true;
                        tab_layout_changed = true;
                    }
                }
                if tab_layout_changed {
                    this.schedule_workspace_tab_session_save(cx);
                }
                if changed {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let mut changed = false;
                    let mut tab_layout_finished = false;
                    if this.sidebar.read(cx).is_resizing {
                        this.sidebar.update(cx, |sb, scx| {
                            sb.is_resizing = false;
                            sb.resize_drag_start_x = None;
                            sb.pending_persist_openbot_width = true;
                            scx.notify();
                        });
                        changed = true;
                    }
                    if this.bot_fusion.side_panel.is_resizing_width
                        || this.bot_fusion.side_panel.is_resizing_split
                    {
                        this.bot_fusion.side_panel.is_resizing_width = false;
                        this.bot_fusion.side_panel.resize_drag_start_x = None;
                        this.bot_fusion.side_panel.resize_pull_overshoot_px = 0.0;
                        this.bot_fusion.side_panel.is_resizing_split = false;
                        this.bot_fusion.side_panel.split_drag_start_y = None;
                        changed = true;
                        tab_layout_finished = true;
                    }
                    if this.floating_tabs.resizing_window.take().is_some() {
                        changed = true;
                        tab_layout_finished = true;
                    }
                    if tab_layout_finished {
                        this.persist_workspace_tab_session_now(cx);
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.try_route_computer_desktop_key_down(event, cx) {
                    cx.stop_propagation();
                    return;
                }
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;
                if this.active_panel == ActiveWorkspacePanel::Settings
                    && this
                        .settings_router
                        .read(cx)
                        .is_recording_point_and_chat_hotkey(cx)
                {
                    let consumed = this.settings_router.update(cx, |sr, scx| {
                        sr.handle_point_and_chat_hotkey_recording_key_down(key, mods, scx)
                    });
                    if consumed {
                        cx.stop_propagation();
                        return;
                    }
                }
                let cmd = mods.platform || mods.control;
                if key.eq_ignore_ascii_case("escape") {
                    if this.overlays.login_modal_open {
                        this.handle_window_key_down(event, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.overlay_stack_top_escape_target() == Some("command_palette")
                        || this.command_palette.is_some()
                    {
                        this.close_command_palette(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.usage_dialog.is_some() {
                        this.close_usage_dialog(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.overlays.whats_new.open {
                        this.close_whats_new_dialog(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(ref cc) = this.channel_create_dialog {
                        if cc.read(cx).ime.has_preedit() {
                            return;
                        }
                        this.close_channel_create_dialog(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(ref gs) = this.global_search_modal {
                        if gs.read(cx).ime.has_preedit() {
                            return;
                        }
                        this.close_global_search_palette(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.floating_dock_handle_escape(cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if this.active_panel == ActiveWorkspacePanel::RemoteComputers
                        && this.overlays.computer_overlay.is_none()
                    {
                        let consumed = this.settings_router.update(cx, |sr, scx| {
                            if let Some(ref sc) = sr.settings_computers {
                                sc.update(scx, |view, vcx| {
                                    if view.permission_modal_open {
                                        view.permission_modal_open = false;
                                        vcx.notify();
                                        return true;
                                    }
                                    if view.page
                                        != crate::views::settings::sections::SettingsComputersPage::Overview
                                    {
                                        view.open_overview();
                                        vcx.notify();
                                        return true;
                                    }
                                    if view.is_input_active() {
                                        view.handle_non_char_key("escape", false, false, vcx);
                                        return true;
                                    }
                                    false
                                })
                            } else {
                                false
                            }
                        });
                        if consumed {
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    if this.active_panel == ActiveWorkspacePanel::Chats {
                        if this.inspector.read(cx).avatar_editor_open {
                            this.inspector.update(cx, |insp, icx| {
                                insp.close_bot_identity_avatar_editor();
                                icx.notify();
                            });
                            cx.stop_propagation();
                            return;
                        }
                        if this.stage.read(cx).profile_popover_open {
                            let navigated_back = this.inspector.update(cx, |insp, icx| {
                                if insp.navigate_back_subpage() {
                                    icx.notify();
                                    true
                                } else {
                                    false
                                }
                            });
                            if !navigated_back {
                                this.set_floating_profile_card_open(false, cx);
                            }
                            cx.stop_propagation();
                            return;
                        }
                        if this.bot_fusion.side_panel.state.maximized
                            && !this.bot_fusion.side_panel.full_view_showing_bot
                            && this.bot_fusion.side_panel.full_view_bot_dock_mode
                                == crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode::ExpandedChat
                        {
                            this.set_full_view_bot_dock_mode(
                                crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode::MinimizedIcon,
                                cx,
                            );
                            cx.stop_propagation();
                            return;
                        }
                        if this.active_focused_side_terminal_id(cx).is_some()
                            && this.handle_side_terminal_key_stroke(
                                "escape",
                                mods.shift,
                                mods.control,
                                mods.alt,
                                mods.platform,
                                None,
                                cx,
                            )
                        {
                            cx.stop_propagation();
                            return;
                        }
                        if this.bot_fusion.side_panel.new_tab_search_focused
                            || this.bot_fusion.side_panel.custom_tab_editor_focused
                            || this.bot_fusion.side_panel.browser_address_focused
                        {
                            this.bot_fusion.side_panel.new_tab_search_focused = false;
                            this.bot_fusion.side_panel.custom_tab_editor_focused = false;
                            this.bot_fusion.side_panel.browser_address_focused = false;
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        if this.is_side_panel_feed_visible(cx) {
                            if let Some(cw) = this.community_workspace.clone() {
                                if cw.update(cx, |w, wcx| {
                                    w.handle_editorial_key_down("escape", false, false, wcx)
                                }) {
                                    cx.stop_propagation();
                                    cx.notify();
                                    return;
                                }
                            }
                        }
                        if this.close_unified_side_panel_popovers() {
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        let closed_insp_pop = this.inspector.update(cx, |insp, icx| {
                            let c = insp.close_openbot_popovers();
                            if c {
                                icx.notify();
                            }
                            c
                        });
                        if closed_insp_pop {
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    let closed_stage_pop = this.stage.update(cx, |st, scx| {
                        let c = st.close_openbot_popovers() || st.clear_text_selection();
                        if c {
                            scx.notify();
                        }
                        c
                    });
                    if closed_stage_pop {
                        this.composer.update(cx, |c, ccx| {
                            c.model_picker_open = false;
                            ccx.notify();
                        });
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    let closed_sb_pop = this.sidebar.update(cx, |sb, scx| {
                        let c = sb.close_openbot_popovers();
                        if c {
                            scx.notify();
                        }
                        c
                    });
                    if closed_sb_pop {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    let closed = this.apple_sidebar.update(cx, |sb, scx| {
                        let c = sb.close_popovers();
                        if c {
                            scx.notify();
                        }
                        c
                    });
                    if closed {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if this.active_panel == ActiveWorkspacePanel::Chats
                        && this.bot_fusion.side_panel.state.maximized
                    {
                        this.exit_unified_side_panel_full_view(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.active_panel == ActiveWorkspacePanel::Chats
                        && this.is_unified_side_panel_open()
                        && !this.inspector.read(cx).is_bot_input_active()
                    {
                        this.close_unified_side_panel(cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                if !this.overlays.login_modal_open && !this.overlays.is_passcode_locked {
                    if this.active_panel == ActiveWorkspacePanel::Browser
                        && !this.has_browser_visual_occlusion_overlay(cx)
                    {
                        if let Some(browser_cmd) =
                            crate::views::browser::resolve_browser_view_command(
                                key,
                                mods,
                                crate::views::browser::BrowserShortcutPlatform::current(),
                            )
                        {
                            let is_single_tab_digit = matches!(
                                browser_cmd,
                                crate::views::browser::BrowserViewCommand::SelectIndex(_)
                            ) && this
                                .browser_workspace
                                .as_ref()
                                .is_none_or(|bw| bw.read(cx).session.tabs.len() <= 1);
                            if !is_single_tab_digit {
                                if let Some(bw) = this.browser_workspace.clone() {
                                    let handled = bw.update(cx, |w, wcx| {
                                        w.handle_browser_view_command(
                                            browser_cmd,
                                            Some(window),
                                            wcx,
                                        )
                                    });
                                    if handled {
                                        cx.stop_propagation();
                                        return;
                                    }
                                }
                            }
                        }
                    } else if this.active_panel == ActiveWorkspacePanel::Chats
                        && this.is_side_panel_browser_visible()
                        && !this.has_browser_visual_occlusion_overlay(cx)
                        && !this.composer.read(cx).is_input_focused
                        && !this.bot_fusion.side_panel.new_tab_search_focused
                        && !this.bot_fusion.side_panel.custom_tab_editor_focused
                        && !this.bot_fusion.side_panel.browser_address_focused
                    {
                        if let Some(browser_cmd) =
                            crate::views::browser::resolve_browser_view_command(
                                key,
                                mods,
                                crate::views::browser::BrowserShortcutPlatform::current(),
                            )
                        {
                            let side_maximized = this.bot_fusion.side_panel.state.maximized
                                && !this.bot_fusion.side_panel.full_view_showing_bot;
                            let browser_focused =
                                this.is_browser_cdp_viewport_focused(window, cx);
                            let handled = match browser_cmd {
                                crate::views::browser::BrowserViewCommand::Select(offset) => {
                                    this.select_side_panel_browser_tab_by_offset(offset, cx)
                                }
                                crate::views::browser::BrowserViewCommand::SelectIndex(target)
                                    if (side_maximized || browser_focused)
                                        && this.bot_fusion.side_panel.browser_tab_ids.len() > 1 =>
                                {
                                    this.select_side_panel_browser_tab_by_index(target, cx)
                                }
                                crate::views::browser::BrowserViewCommand::NewTab => {
                                    this.open_new_browser_tab_from_side_panel(false, cx);
                                    true
                                }
                                crate::views::browser::BrowserViewCommand::Close => {
                                    if let Some(tid) =
                                        this.bot_fusion.side_panel.active_browser_tab_id.clone()
                                    {
                                        this.close_side_panel_browser_tab(&tid, cx);
                                        true
                                    } else {
                                        false
                                    }
                                }
                                crate::views::browser::BrowserViewCommand::FocusAddress => {
                                    let cur_url = this
                                        .bot_fusion
                                        .side_panel
                                        .state
                                        .browser
                                        .address_input
                                        .clone();
                                    this.focus_side_panel_browser_address(&cur_url, cx);
                                    true
                                }
                                _ => false,
                            };
                            if handled {
                                cx.stop_propagation();
                                return;
                            }
                        }
                    }
                    let browser_viewport_focused =
                        this.is_browser_cdp_viewport_focused(window, cx);
                    if !browser_viewport_focused {
                        if cmd
                            && mods.shift
                            && !mods.alt
                            && key.eq_ignore_ascii_case("f")
                            && this.active_panel == ActiveWorkspacePanel::Chats
                            && this.theme_state.palette.is_apple_style()
                        {
                            this.toggle_unified_side_panel_maximize(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if cmd && !mods.alt && !mods.shift && key.eq_ignore_ascii_case("k") {
                            this.toggle_global_search_palette(None, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if cmd && mods.shift && !mods.alt && key.eq_ignore_ascii_case("e") {
                            this.toggle_global_search_palette(Some(GlobalSearchTab::Files), cx);
                            cx.stop_propagation();
                            return;
                        }
                        if cmd && !mods.alt && !mods.shift && key.eq_ignore_ascii_case("b") {
                            let active_panel = this.active_panel;
                            let toggled = this.sidebar.update(cx, |sb, scx| {
                                let changed = crate::views::app_shell::openbot_shell_layout::apply_cmd_b_sidebar_toggle(
                                    active_panel,
                                    sb,
                                );
                                if changed {
                                    scx.notify();
                                }
                                changed
                            });
                            if toggled {
                                cx.stop_propagation();
                                cx.notify();
                            }
                            return;
                        }
                        if cmd && !mods.alt && !mods.shift && key == "[" {
                            this.navigate_chat_history(-1, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if cmd && !mods.alt && !mods.shift && key == "]" {
                            this.navigate_chat_history(1, cx);
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                this.handle_window_key_down(event, window, cx);
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if this.try_route_computer_desktop_key_up(event, cx) {
                    cx.stop_propagation();
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(ob_frame)
            .child(ime_canvas)
            .when_some(update_banner, |el, banner| el.child(banner))
            .child(
                div()
                    .id("app-shell-window-row")
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .bg(ob_frame)
                    .when(!is_narrow_viewport && !is_browser_full_view, |row| {
                        row.child(self.apple_sidebar.clone())
                    })
                    .child(
                        div()
                            .id("app-shell-workspace-frame")
                            .relative()
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .bg(ob_frame)
                            .when(!shell_frame.narrow_viewport && !is_browser_full_view, |el| {
                                el.pr(px(shell_frame.workspace_margin_px))
                                    .pb(px(shell_frame.workspace_margin_px))
                            })
                            .when(shell_frame.top_chrome_visible && !is_browser_full_view, |el| {
                                let topbar_slot_w = if effective_sidebar_hidden {
                                    shell_frame.top_row_tabs_start_px
                                } else {
                                    effective_sidebar_w.max(88.0)
                                };
                                el.child(
                                    div()
                                        .id("app-shell-top-chrome-strip")
                                        .w_full()
                                        .h(px(shell_frame.top_chrome_height_px))
                                        .flex_shrink_0()
                                        .bg(ob_frame)
                                        .flex()
                                        .items_center()
                                        .when(want_external_topbar, |strip| {
                                            strip.child(
                                                div()
                                                    .w(px(topbar_slot_w))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .child(render_openbot_sidebar_topbar(
                                                        sidebar_can_back,
                                                        sidebar_can_forward,
                                                        effective_sidebar_compact,
                                                        effective_sidebar_hidden,
                                                        &pal,
                                                        cx,
                                                        |this, cx| this.navigate_chat_history(-1, cx),
                                                        |this, cx| this.navigate_chat_history(1, cx),
                                                        |this, cx| {
                                                            this.sidebar.update(cx, |sb, scx| {
                                                                sb.toggle_openbot_compact_from_user();
                                                                scx.notify();
                                                            });
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(want_external_stage_header, |strip| {
                                            let (st_snap, st_extra) = {
                                                let st = self.stage.read(cx);
                                                (
                                                    (
                                                        st.active_chat_id,
                                                        st.chat_title.clone(),
                                                        st.chat_subtitle.clone(),
                                                        st.chat_avatar_initials.clone(),
                                                        st.chat_avatar_url.clone(),
                                                        st.active_fabushi_bot.clone(),
                                                        st.is_bot_chat,
                                                        st.is_effective_group_chat(),
                                                        st.group_member_tiles.clone(),
                                                        st.group_member_briefs.clone(),
                                                        st.bot_activity_state.clone(),
                                                        st.active_thread_id.clone(),
                                                        st.thread_tabs.clone(),
                                                        st.active_model_label.clone(),
                                                        st.active_thinking_effort.clone(),
                                                        st.model_picker_open,
                                                        st.pinned_popover_entries().len(),
                                                        st.pinned_popover_open,
                                                        st.search_open,
                                                        st.more_menu_open,
                                                        st.is_inspector_open || st.is_bot_companion_open,
                                                        st.effective_stage_width(),
                                                        st.message_ttl_seconds,
                                                    ),
                                                    (
                                                        st.is_channel_isolated,
                                                        st.is_archived_chat,
                                                        st.provider_connected,
                                                        st.pending_model_badge.clone(),
                                                        st.reduced_motion,
                                                        st.window_glass,
                                                        st.thread_tab_menu_id.clone(),
                                                    ),
                                                )
                                            };
                                            let lang_hdr = self.active_lang_id().to_string();
                                            let header_tiles = (!st_snap.8.is_empty()).then_some(st_snap.8.as_slice());
                                            let props = OpenBotHeaderProps {
                                                chat_id: st_snap.0,
                                                title: &st_snap.1,
                                                subtitle: &st_snap.2,
                                                initials: &st_snap.3,
                                                avatar_url: st_snap.4.as_deref(),
                                                active_fabushi_bot: st_snap.5.as_ref(),
                                                is_bot_chat: st_snap.6,
                                                is_group_chat: st_snap.7,
                                                group_member_tiles: header_tiles,
                                                group_member_briefs: &st_snap.9,
                                                bot_activity_state: &st_snap.10,
                                                active_thread_id: st_snap.11.as_deref(),
                                                thread_tabs: &st_snap.12,
                                                thread_tab_menu_id: st_extra.6.as_deref(),
                                                active_model_label: &st_snap.13,
                                                active_thinking_effort: &st_snap.14,
                                                model_picker_open: st_snap.15,
                                                pinned_count: st_snap.16,
                                                pinned_popover_open: st_snap.17,
                                                search_open: st_snap.18,
                                                more_menu_open: st_snap.19,
                                                side_panel_open: st_snap.20,
                                                right_panel_slot_open,
                                                external_hosted: true,
                                                available_width_px: if shell_frame.stage_column_rect.width > 0.0 {
                                                    shell_frame.stage_column_rect.width
                                                } else {
                                                    st_snap.21
                                                },
                                                is_isolated_lock: st_snap.7 && st_extra.0,
                                                is_archived: st_extra.1,
                                                provider_connected: st_extra.2,
                                                pending_model_badge: st_extra.3.as_deref(),
                                                reduced_motion: st_extra.4,
                                                window_glass: st_extra.5,
                                                sidebar_closed: effective_sidebar_hidden,
                                                topbar_controls_right_edge_px: topbar_slot_w,
                                                message_ttl_seconds: st_snap.22,
                                            };
                                            strip
                                                .when(!unified_maximized, |s| {
                                                    s.child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .h_full()
                                                            .child(
                                                                render_openbot_conversation_header(
                                                                    &props,
                                                                    &pal,
                                                                    &lang_hdr,
                                                                    cx,
                                                                    |this, action, cx| {
                                                                        this.stage.update(
                                                                            cx,
                                                                            |st, scx| {
                                                                                st.handle_topbar_action(
                                                                                    action, scx,
                                                                                );
                                                                            },
                                                                        );
                                                                        cx.notify();
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                                })
                                                .when(right_panel_slot_open, |s| {
                                                    if use_unified_openbot_side_panel {
                                                        s.child(
                                                            self.render_unified_side_panel_top_header(
                                                                right_panel_slot_w,
                                                                unified_maximized,
                                                                &pal,
                                                                cx,
                                                            ),
                                                        )
                                                    } else {
                                                        s.child(
                                                            render_openbot_right_panel_top_slot(
                                                                right_panel_slot_w,
                                                                &pal,
                                                                cx,
                                                                |this, cx| {
                                                                    this.stage.update(
                                                                        cx,
                                                                        |st, scx| {
                                                                            st.handle_topbar_action(
                                                                                TopBarUiAction::ToggleSidePanel,
                                                                                scx,
                                                                            );
                                                                        },
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            ),
                                                        )
                                                    }
                                                })
                                        })
                                        .when(!want_external_stage_header, |strip| {
                                            strip.child(
                                                div()
                                                    .flex_1()
                                                    .h_full()
                                                    .window_control_area(WindowControlArea::Drag),
                                            )
                                        })
                                        .when(!self.is_authenticated, |strip| {
                                            let lang_login = self.active_lang_id();
                                            let login_btn_bg = rgb(pal.accent);
                                            let login_btn_hover =
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    pal.accent,
                                                    0.88,
                                                );
                                            strip.child(
                                                div()
                                                    .id("app-shell-topbar-login-btn")
                                                    .cursor_pointer()
                                                    .h(px(26.0))
                                                    .px(px(13.0))
                                                    .ml(px(6.0))
                                                    .mr(px(8.0))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(login_btn_bg)
                                                    .hover(move |s| s.bg(login_btn_hover))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.open_login_modal(None, None, cx);
                                                        }),
                                                    )
                                                    .child(tr_str(lang_login, "登录", "Sign In")),
                                            )
                                        }),
                                )
                            })
                            .when(
                                audio_bar_visible && !is_browser_full_view,
                                |el| el.child(self.audio_player_bar.clone()),
                            )
                            .child(workspace_card)
                            .when(host_top_chrome_stage_avatar, |el| {
                                let chat_left_in_frame = (shell_frame.stage_column_rect.x
                                    - shell_frame.canvas_card_rect.x)
                                    .max(0.0);
                                let chat_w_in_frame =
                                    shell_frame.stage_column_rect.width.max(0.0);
                                let lang_av_str = self.active_lang_id();
                                let needs_avatar_sync = {
                                    let st = self.stage.read(cx);
                                    let host = self.top_chrome_avatar.read(cx);
                                    let activity_lbl = (!st.bot_activity_state.trim().is_empty()
                                        && !st
                                            .bot_activity_state
                                            .eq_ignore_ascii_case("idle"))
                                    .then(|| st.format_bot_activity_label());
                                    let hide_center = st.profile_popover_open
                                        || st.profile_avatar_transition_hidden;
                                    !host.matches_probe(&st.side_chats_trigger_bounds_probe)
                                        || !host.snapshot.as_ref().is_some_and(|cur| {
                                            cur.matches_borrowed(
                                                st.active_chat_id,
                                                st.peer_user_id,
                                                &st.chat_title,
                                                &st.chat_subtitle,
                                                &st.chat_avatar_initials,
                                                st.chat_avatar_url.as_deref(),
                                                st.active_fabushi_bot.as_ref(),
                                                st.is_bot_chat,
                                                st.is_effective_group_chat(),
                                                &st.group_member_tiles,
                                                &st.group_member_briefs,
                                                &st.group_header_members,
                                                &st.bot_activity_state,
                                                activity_lbl.as_deref(),
                                                st.active_thread_label(),
                                                st.draft_side_chat,
                                                st.side_chats_popover_open,
                                                st.profile_popover_open,
                                                hide_center,
                                                chat_left_in_frame,
                                                chat_w_in_frame,
                                                &pal,
                                                lang_av_str,
                                            )
                                        })
                                };
                                if needs_avatar_sync {
                                    let lang_owned = lang_av_str.to_string();
                                    let (next_snap, next_probe) = {
                                        let st = self.stage.read(cx);
                                        let activity_lbl = (!st.bot_activity_state.trim().is_empty()
                                            && !st
                                                .bot_activity_state
                                                .eq_ignore_ascii_case("idle"))
                                        .then(|| st.format_bot_activity_label());
                                        (
                                            TopChromeAvatarSnapshot {
                                                chat_id: st.active_chat_id,
                                                peer_user_id: st.peer_user_id,
                                                title: st.chat_title.clone(),
                                                subtitle: st.chat_subtitle.clone(),
                                                initials: st.chat_avatar_initials.clone(),
                                                avatar_url: st.chat_avatar_url.clone(),
                                                active_fabushi_bot: st.active_fabushi_bot.clone(),
                                                is_bot_chat: st.is_bot_chat,
                                                is_group_chat: st.is_effective_group_chat(),
                                                group_member_tiles: st.group_member_tiles.clone(),
                                                group_member_briefs: st.group_member_briefs.clone(),
                                                group_header_members: st
                                                    .group_header_members
                                                    .clone(),
                                                bot_activity_state: st.bot_activity_state.clone(),
                                                bot_activity_label: activity_lbl,
                                                active_thread_label: st
                                                    .active_thread_label()
                                                    .map(str::to_string),
                                                draft_side_chat: st.draft_side_chat,
                                                side_chats_open: st.side_chats_popover_open,
                                                profile_popover_open: st.profile_popover_open,
                                                hide_center_avatar: st.profile_popover_open
                                                    || st.profile_avatar_transition_hidden,
                                                chat_left_px: chat_left_in_frame,
                                                chat_width_px: chat_w_in_frame,
                                                palette: pal,
                                                lang_id: lang_owned,
                                            },
                                            st.side_chats_trigger_bounds_probe.clone(),
                                        )
                                    };
                                    self.top_chrome_avatar.update(cx, |host, _| {
                                        host.sync_snapshot_for_render(
                                            Some(next_snap),
                                            Some(next_probe),
                                        );
                                    });
                                }
                                let top_chrome_flying_el = profile_motion_frame
                                    .show_flying_avatar
                                    .then(|| {
                                        self.bot_fusion
                                            .profile_card_motion
                                            .avatar_snapshot
                                            .as_ref()
                                            .map(|snap| {
                                                let sz = profile_motion_frame.avatar_size_px;
                                                let left_x = chat_left_in_frame
                                                    + profile_motion_frame.avatar_center_x
                                                    - sz * 0.5;
                                                let start_top_y = if snap.is_bot {
                                                    MUSE_STAGE_TOP_CHROME_BOT_TOP_OFFSET_PX
                                                } else {
                                                    MUSE_STAGE_TOP_CHROME_PEER_TOP_OFFSET_PX
                                                };
                                                let end_top_y_in_stage = if profile_motion_frame
                                                    .compact_card
                                                {
                                                    profile_motion_frame.edge_inset_px + 10.0
                                                } else {
                                                    profile_motion_frame.edge_inset_px
                                                        + crate::views::app_shell::shell_bot_fusion::PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD
                                                };
                                                let end_top_y = shell_frame.top_chrome_height_px
                                                    + 1.0
                                                    + end_top_y_in_stage;
                                                let p = profile_motion_frame.eased_progress;
                                                let top_y =
                                                    start_top_y + (end_top_y - start_top_y) * p;
                                                div()
                                                    .id("muse-floating-avatar-flight")
                                                    .absolute()
                                                    .left(px(left_x))
                                                    .top(px(top_y))
                                                    .w(px(sz))
                                                    .h(px(sz))
                                                    .child(self.render_flying_profile_avatar(
                                                        snap, sz, &pal,
                                                    ))
                                            })
                                    })
                                    .flatten();
                                el.child(self.top_chrome_avatar.clone())
                                    .when_some(top_chrome_flying_el, |f, fl| f.child(fl))
                            })
                            .when(!host_top_chrome_stage_avatar, |el| {
                                if self.top_chrome_avatar.read(cx).has_snapshot() {
                                    self.top_chrome_avatar.update(cx, |host, _| {
                                        host.sync_snapshot_for_render(None, None);
                                    });
                                }
                                el
                            }),
                    ),
            )
            .when(show_conn_banner && !has_blocking_overlay, |el| {
                let pill_bg = if pal.mode.is_dark() {
                    hsla(0.0, 0.0, 0.14, 0.92)
                } else {
                    hsla(0.0, 0.0, 0.12, 0.84)
                };
                el.child(
                    div()
                        .id("app-shell-connecting-pill")
                        .absolute()
                        .bottom(px(pal.scaled_px(14.0)))
                        .right(px(pal.scaled_px(14.0)))
                        .px(px(pal.scaled_px(12.0)))
                        .py(px(pal.scaled_px(6.0)))
                        .rounded(px(999.0))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(hsla(0.0, 0.0, 1.0, 0.10))
                        .shadow_md()
                        .flex()
                        .items_center()
                        .gap(px(pal.scaled_px(7.0)))
                        .child(
                            div()
                                .w(px(pal.scaled_px(7.0)))
                                .h(px(pal.scaled_px(7.0)))
                                .rounded(px(999.0))
                                .bg(rgb(pal.accent)),
                        )
                        .child(
                            div()
                                .text_size(px(pal.scaled_px(12.0)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .child(conn_banner_text),
                        ),
                )
            })
            .when_some(self.rtc_talk.talk_mode_overlay.clone(), |el, ov| el.child(self.render_talk_mode_overlay(ov, cx)))
            .when_some(self.overlays.media_viewer_overlay.clone(), |el, ov| el.child(self.render_media_viewer_overlay(ov)))
            .when(self.overlays.video_pip_state.is_some(), |el| el.child(self.render_video_pip_overlay(cx)))
            .when(self.downloads_manager.read(cx).active_count() > 0 && !self.downloads_manager.read(cx).is_open, |el| el.child(self.render_active_transfers_pill(cx)))
            .when(self.downloads_manager.read(cx).is_open, |el| el.child(self.render_downloads_manager_overlay(cx)))
            .when_some(self.overlays.iv_viewer_overlay.clone(), |el, ov| el.child(self.render_iv_viewer_overlay(ov)))
            .children(self.render_miniapp_overlays_with_layout(
                occ_ctx_with_sheet,
                &occ_ctx_for_sheet,
                side_panel_rect_opt,
                chat_col_rect_opt,
                cx,
            ))
            .when(contacts_open, |el| el.child(self.render_contacts_modal_overlay(cx)))
            .when_some(creation_modal, |el, kind| el.child(self.render_sidebar_creation_modal_overlay(kind, cx)))
            .when(self.active_panel == ActiveWorkspacePanel::Calls, |el| el.child(self.render_calls_modal_overlay(cx)))
            .when(self.active_panel == ActiveWorkspacePanel::Settings, |el| el.child(self.settings_router.clone().into_any_element()))
            .when(self.active_panel == ActiveWorkspacePanel::TaskCenter, |el| el.child(self.render_task_center_modal_overlay(cx)))
            .when(self.active_panel == ActiveWorkspacePanel::McpTools, |el| el.child(self.render_mcp_tools_modal_overlay(cx)))
            .when(rail_more_open, |el| el.child(self.render_rail_more_menu_overlay(vp_h, cx)))
            .when(rail_help_open, |el| el.child(self.render_rail_help_menu_overlay(cx)))
            .when(account_popover_open, |el| el.child(self.render_account_popover_overlay(cx)))
            .child(self.modal_container.clone())
            .when(show_bot_identity_edit_modal, |el| {
                el.child(self.render_bot_identity_avatar_edit_modal_overlay(
                    effective_vp_w,
                    effective_vp_h,
                    cx,
                ))
            })
            .when(publish_review_modal_open, |el| {
                el.child(self.render_publish_review_modal_overlay(cx))
            })
            .when_some(self.overlays.computer_overlay.clone(), |el, ov| el.child(self.render_remote_computer_overlay(ov)))
            .when_some(self.render_cua_teleport_consent_modal(cx), |el, ov| el.child(ov))
            .when_some(self.global_search_modal.clone(), |el, ov| el.child(ov))
            .when_some(self.usage_dialog.clone(), |el, ov| {
                el.child(self.render_usage_dialog_overlay(ov, cx))
            })
            .when_some(self.command_palette.clone(), |el, ov| el.child(ov))
            .when_some(self.channel_create_dialog.clone(), |el, ov| el.child(ov))
            .when_some(
                render_tab_hints_overlay(&self.tab_hint_state, &pal, self.active_lang_id()),
                |el, ov| el.child(ov),
            )
            .when(self.overlays.whats_new.open, |el| {
                el.child(self.render_whats_new_overlay(effective_vp_w, effective_vp_h, cx))
            })
            .when(!self.overlays.is_passcode_locked, |el| {
                let has_local_hub_remote_sessions = self.remote_host.services_bootstrapped
                    && shared_remote_engine().hub.active_remote_count() > 0;
                let (controlled_sessions, first_consent, consent_total) =
                    if self.computers.active_sessions.is_empty() && !has_local_hub_remote_sessions {
                        (Vec::new(), None, 0usize)
                    } else {
                        let mut merged_sessions = self.computers.active_sessions.clone();
                        if has_local_hub_remote_sessions {
                            for remote_s in shared_remote_engine().hub.active_remote_sessions() {
                                if !merged_sessions
                                    .iter()
                                    .any(|s| s.session_id == remote_s.session_id)
                                {
                                    merged_sessions.push(remote_s);
                                }
                            }
                        }
                        let mut controlled = Vec::new();
                        let mut pending_consents = Vec::new();
                        for sess in merged_sessions {
                            if sess.consent_status.as_deref() == Some("pending_host_consent") {
                                pending_consents.push(sess);
                            } else {
                                controlled.push(sess);
                            }
                        }
                        let total = pending_consents.len();
                        let first = pending_consents.into_iter().next();
                        (controlled, first, total)
                    };
                el.when(!controlled_sessions.is_empty(), |el| {
                    el.child(self.render_host_being_controlled_banner(&controlled_sessions, cx))
                })
                .when_some(
                    self.computers.pending_approvals.first().cloned(),
                    |el, pending| el.child(self.render_pending_computer_approval_banner(&pending, cx)),
                )
                .when_some(first_consent, |el, consent| {
                    el.child(self.render_pending_assist_consent_banner(&consent, consent_total, cx))
                })
                .when(
                    self.bot_browser.first_creation_banner_open
                        && self.bot_browser.last_recovery_key_notice.is_some(),
                    |el| el.child(self.render_vault_first_setup_notice_banner(cx)),
                )
                .when(self.overlays.login_modal_open, |el| {
                    let backdrop_bg =
                        crate::views::app_shell::modal_container::macos_modal_backdrop_rgba(pal);
                    el.child(
                        div()
                            .id("app-shell-login-modal-backdrop")
                            .absolute()
                            .inset_0()
                            .size_full()
                            .occlude()
                            .bg(backdrop_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(px(24.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_login_modal(cx);
                                }),
                            )
                            .child(
                                div()
                                    .id("app-shell-login-modal-card-host")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(self.auth_wizard.clone()),
                            ),
                    )
                })
                .when(has_blocking_overlay, |el| {
                    el.when_some(current_toast, |el, toast| {
                        el.child(self.render_toast_banner(toast.text, pal, cx))
                    })
                })
            })
            .when(self.overlays.is_passcode_locked, |el| {
                el.child(self.render_passcode_lock_overlay(cx))
            })
            .into_any_element()
    }
}

impl AppShell {
    /// Ensures `self.theme_state.palette` carries OpenBot `383a35d2` monochrome surfaces and
    /// propagates it to child views when changed (idempotent; zero redundant render work).
    fn ensure_openbot_chrome_palette(&mut self, cx: &mut Context<Self>) {
        let ob_pal = self.theme_state.palette.with_openbot_chrome();
        if ob_pal == self.theme_state.palette {
            return;
        }
        self.theme_state.palette = ob_pal;
        let lang = self.active_lang_id().to_string();
        propagate_theme_and_locale(
            ShellThemeTargets {
                nav_rail: &self.nav_rail,
                apple_sidebar: &self.apple_sidebar,
                content_hub: &self.content_hub,
                main_menu_drawer: &self.main_menu_drawer,
                sidebar: &self.sidebar,
                stage: &self.stage,
                composer: &self.composer,
                inspector: &self.inspector,
                modal_container: &self.modal_container,
                tasks_workspace: &self.tasks_workspace,
                audio_player_bar: &self.audio_player_bar,
                downloads_manager: &self.downloads_manager,
                browser_workspace: self.browser_workspace.as_ref(),
                openbot_workspace: self.openbot_workspace.as_ref(),
                community_workspace: self.community_workspace.as_ref(),
                talk_mode_overlay: self.rtc_talk.talk_mode_overlay.as_ref(),
                computer_overlay: self.overlays.computer_overlay.as_ref(),
                media_viewer_overlay: self.overlays.media_viewer_overlay.as_ref(),
                iv_viewer_overlay: self.overlays.iv_viewer_overlay.as_ref(),
                auth_wizard: &self.auth_wizard,
                settings_router: &self.settings_router,
                miniapp_overlay: self.miniapps.miniapp_overlay.as_ref(),
                create_bot_box: self.miniapps.create_bot_box.as_ref(),
                global_search_modal: self.global_search_modal.as_ref(),
                channel_create_dialog: self.channel_create_dialog.as_ref(),
            },
            &ob_pal,
            &lang,
            cx,
        );
        self.sync_point_and_chat_theme_and_locale();
    }

    /// Processes OpenBot sidebar `+` menu / search / navigation callbacks and tracks chat history.
    fn process_openbot_sidebar_hooks(&mut self, cx: &mut Context<Self>) {
        let (needs_update, contacts_open_sb) = {
            let sb = self.sidebar.read(cx);
            (
                sb.selection_revision != self.last_nav_observed_selection_rev
                    || sb.pending_nav_back
                    || sb.pending_nav_forward
                    || sb.pending_open_global_search
                    || sb.pending_open_create_agent_studio
                    || sb.pending_open_new_group
                    || sb.pending_open_new_folder,
                sb.is_contacts_modal_open,
            )
        };
        if !needs_update {
            if !contacts_open_sb
                && self.apple_sidebar.read(cx).highlighted_destination
                    == Some(crate::views::apple_sidebar::AppleSidebarSection::Contacts)
                && !matches!(
                    self.modal_container.read(cx).dialog.kind,
                    Some(ModalDialogKind::Contacts)
                )
            {
                self.sync_apple_sidebar_to_active_panel(cx);
            }
            return;
        }
        let (
            active_chat,
            sel_rev,
            nav_back,
            nav_fwd,
            open_gs,
            open_agent_studio,
            open_new_group,
            open_new_folder,
        ) = self.sidebar.update(cx, |sb, _| {
            (
                sb.active_chat_id,
                sb.selection_revision,
                sb.take_pending_nav_back(),
                sb.take_pending_nav_forward(),
                sb.take_pending_open_global_search(),
                sb.take_pending_open_create_agent_studio(),
                sb.take_pending_open_new_group(),
                sb.take_pending_open_new_folder(),
            )
        });

        if sel_rev != self.last_nav_observed_selection_rev {
            self.last_nav_observed_selection_rev = sel_rev;
            if let Some(cid) = active_chat {
                if !self.chat_nav_suppress_push {
                    self.chat_nav_history.push(cid);
                }
                self.sync_sidebar_nav_flags(cx);
            }
        }

        if nav_back {
            self.navigate_chat_history(-1, cx);
        }
        if nav_fwd {
            self.navigate_chat_history(1, cx);
        }
        if open_gs {
            self.open_global_search_palette(None, cx);
        }
        if open_agent_studio {
            if self.require_auth_or_prompt_login(
                "登录后即可创建云端 Fabushi Bot",
                "Sign in to create a Fabushi Bot",
                cx,
            ) {
                self.open_fabushi_creator_modal(cx);
            }
        }
        if open_new_group {
            if self.require_auth_or_prompt_login(
                "登录后即可创建群聊",
                "Sign in to create a group",
                cx,
            ) {
                if self.theme_state.palette.is_apple_style() {
                    self.open_channel_create_dialog(cx);
                } else {
                    let title = tr_str(self.active_lang_id(), "新建群聊", "New Group").to_string();
                    self.open_modal_dialog(title, ModalDialogKind::NewGroup, 420.0, 520.0, cx);
                }
            }
        }
        if open_new_folder {
            self.navigate_settings_to(SettingsSectionType::Folders, cx);
        }
        let contacts_modal_active = self.sidebar.read(cx).is_contacts_modal_open
            || matches!(
                self.modal_container.read(cx).dialog.kind,
                Some(ModalDialogKind::Contacts)
            );
        if !contacts_modal_active
            && self.apple_sidebar.read(cx).highlighted_destination
                == Some(crate::views::apple_sidebar::AppleSidebarSection::Contacts)
        {
            self.sync_apple_sidebar_to_active_panel(cx);
        }
    }

    /// Resolves canonical cloud bot avatar metadata `(agent_id_seed, avatar_shape, avatar_color)`
    /// for a bot chat or bot user ID across `fabushi_bots`, `sidebar.bot_grok_avatars`, and
    /// `session_sync.rich_chats_by_id`.
    pub(crate) fn resolve_bot_avatar_spec(
        &self,
        chat_id: u64,
        peer_user_id: Option<u64>,
        sb: &ChatSidebar,
    ) -> Option<(String, String, String)> {
        if let Some(fb) = self.miniapps.fabushi_bots.iter().find(|fb| {
            fb.companion_chat_id == Some(chat_id as i64)
                || peer_user_id.is_some_and(|uid| uid > 0 && fb.bot_user_id == uid as i64)
                || (fb.bot_user_id > 0 && fb.bot_user_id as u64 == chat_id)
        }) {
            let seed = if !fb.agent_id.trim().is_empty() {
                fb.agent_id.clone()
            } else if fb.bot_user_id > 0 {
                format!("bot-{}", fb.bot_user_id)
            } else {
                format!("bot-{chat_id}")
            };
            return Some((seed, fb.avatar_shape.clone(), fb.avatar_color.clone()));
        }
        if let Some(gv) = sb.bot_grok_avatars.get(&chat_id) {
            let seed = if !gv.agent_id.trim().is_empty() {
                gv.agent_id.clone()
            } else {
                format!("bot-{chat_id}")
            };
            return Some((seed, gv.shape.clone(), gv.color.clone()));
        }
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if rc.is_bot
                && (rc.peer_avatar_shape.is_some()
                    || rc.peer_avatar_color.is_some()
                    || rc.peer_agent_id.is_some())
            {
                let seed = rc
                    .peer_agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("bot-{chat_id}"));
                return Some((
                    seed,
                    rc.peer_avatar_shape.clone().unwrap_or_default(),
                    rc.peer_avatar_color.clone().unwrap_or_default(),
                ));
            }
        }
        None
    }

    fn encode_global_search_bot_avatar(seed: &str, shape: &str, color: &str) -> String {
        format!("botavatar|{seed}|{shape}|{color}")
    }

    /// Collects live Fabushi bots + Telegram contacts for `ChannelCreateDialogModal`.
    pub fn collect_channel_create_candidates(&self, cx: &App) -> Vec<ChannelCreateMemberCandidate> {
        let sb = self.sidebar.read(cx);
        let mut out = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();
        let mut seen_user_ids = std::collections::HashSet::new();
        for d in &sb.dialogs {
            let is_group = sb.group_chat_ids.contains(&d.id)
                || sb.channel_chat_ids.contains(&d.id)
                || d.folder == "Groups"
                || d.folder == "Channels";
            if is_group || sb.saved_messages_id == Some(d.id) {
                continue;
            }
            let rc_opt = self.session_sync.rich_chats_by_id.get(&d.id);
            let is_bot = sb.bot_ids.contains(&d.id)
                || d.folder == "Bots"
                || rc_opt.is_some_and(|rc| rc.is_bot);
            let fb_match = self.miniapps.fabushi_bots.iter().find(|fb| {
                fb.companion_chat_id == Some(d.id as i64)
                    || rc_opt
                        .and_then(|rc| rc.peer_user_id)
                        .is_some_and(|uid| uid > 0 && fb.bot_user_id == uid as i64)
                    || (fb.bot_user_id > 0 && fb.bot_user_id as u64 == d.id)
            });

            // Resolve the real server `user_id` — NEVER fall back to DM `chat_id` (`d.id`),
            // which would trigger a SQLite FK error on `chat_members.user_id`.
            let user_id = fb_match
                .and_then(|fb| (fb.bot_user_id > 0).then_some(fb.bot_user_id as u64))
                .or_else(|| rc_opt.and_then(|rc| rc.peer_user_id.filter(|&u| u > 0)))
                .or_else(|| {
                    self.session_sync
                        .chat_peer_user_ids
                        .get(&d.id)
                        .copied()
                        .filter(|&u| u > 0)
                });
            let uname = fb_match
                .map(|fb| fb.username.trim().trim_start_matches('@').to_string())
                .filter(|u| !u.is_empty())
                .or_else(|| {
                    rc_opt.and_then(|rc| {
                        rc.peer_username
                            .as_deref()
                            .or(rc.username.as_deref())
                            .map(|u| u.trim().trim_start_matches('@').to_string())
                            .filter(|u| !u.is_empty())
                    })
                });
            let key = user_id
                .map(|uid| format!("user-{uid}"))
                .unwrap_or_else(|| format!("peer-{}", d.id));
            if !seen_keys.insert(key.clone()) {
                continue;
            }
            if let Some(uid) = user_id {
                seen_user_ids.insert(uid);
            }
            let (avatar_seed, avatar_shape, avatar_color) = if is_bot {
                if let Some((seed, shape, color)) = self.resolve_bot_avatar_spec(d.id, user_id, &sb)
                {
                    (
                        Some(seed),
                        (!shape.trim().is_empty()).then_some(shape),
                        (!color.trim().is_empty()).then_some(color),
                    )
                } else {
                    (Some(format!("bot-{}", d.id)), None, None)
                }
            } else {
                (None, None, None)
            };
            let description = fb_match
                .map(|fb| fb.description.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| d.last_message.clone());
            out.push(ChannelCreateMemberCandidate {
                id: key,
                user_id,
                username: uname,
                name: d.peer_name.clone(),
                description,
                is_bot,
                avatar_seed,
                avatar_shape,
                avatar_hue: None,
                avatar_color,
                avatar_url: None,
            });
        }

        // Include any cloud Fabushi bots not yet materialized in the sidebar dialog list.
        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id <= 0 {
                continue;
            }
            let uid = fb.bot_user_id as u64;
            if !seen_user_ids.insert(uid) {
                continue;
            }
            let key = format!("user-{uid}");
            if !seen_keys.insert(key.clone()) {
                continue;
            }
            let seed = if !fb.agent_id.trim().is_empty() {
                fb.agent_id.clone()
            } else {
                format!("bot-{uid}")
            };
            let uname = fb.username.trim().trim_start_matches('@').to_string();
            out.push(ChannelCreateMemberCandidate {
                id: key,
                user_id: Some(uid),
                username: (!uname.is_empty()).then_some(uname),
                name: if fb.display_name.trim().is_empty() {
                    fb.agent_id.clone()
                } else {
                    fb.display_name.clone()
                },
                description: fb.description.clone(),
                is_bot: true,
                avatar_seed: Some(seed),
                avatar_shape: (!fb.avatar_shape.trim().is_empty()).then(|| fb.avatar_shape.clone()),
                avatar_hue: None,
                avatar_color: (!fb.avatar_color.trim().is_empty()).then(|| fb.avatar_color.clone()),
                avatar_url: None,
            });
        }

        // Include synced contacts not yet present in dialogs.
        for c in &self.session_sync.contacts_list {
            if c.user_id == 0 || Some(c.user_id) == self.session_sync.user_id {
                continue;
            }
            if !seen_user_ids.insert(c.user_id) {
                continue;
            }
            let key = format!("user-{}", c.user_id);
            if !seen_keys.insert(key.clone()) {
                continue;
            }
            let full_name = format!("{} {}", c.first_name, c.last_name.as_deref().unwrap_or(""))
                .trim()
                .to_string();
            let name = if !full_name.is_empty() {
                full_name
            } else if let Some(ref u) = c.username {
                format!("@{u}")
            } else {
                format!("User {}", c.user_id)
            };
            out.push(ChannelCreateMemberCandidate {
                id: key,
                user_id: Some(c.user_id),
                username: c
                    .username
                    .as_deref()
                    .map(|u| u.trim().trim_start_matches('@').to_string())
                    .filter(|u| !u.is_empty()),
                name,
                description: c
                    .username
                    .as_deref()
                    .map(|u| format!("@{u}"))
                    .unwrap_or_default(),
                is_bot: c.is_bot,
                avatar_seed: c.is_bot.then(|| format!("bot-{}", c.user_id)),
                avatar_shape: None,
                avatar_hue: None,
                avatar_color: None,
                avatar_url: None,
            });
        }

        out.sort_by(|a, b| b.is_bot.cmp(&a.is_bot).then_with(|| a.name.cmp(&b.name)));
        out
    }

    /// Opens OpenBot's `440px` `ChannelCreateDialogModal` populated with live bots & contacts.
    pub fn open_channel_create_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.require_auth_or_prompt_login(
            "登录后即可创建群聊或频道",
            "Sign in to create a group or channel",
            cx,
        ) {
            return;
        }
        self.occlude_browser_for_overlay(cx);
        self.ime.clear_preedit();
        self.global_search_modal = None;
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let candidates = self.collect_channel_create_candidates(cx);
        let modal = cx.new(|mcx| ChannelCreateDialogModal::new(candidates, pal, lang, mcx));
        cx.observe(&modal, |shell, ent, cx| {
            let (submit, close) =
                ent.update(cx, |m, _| (m.take_pending_submit(), m.take_pending_close()));
            if close {
                shell.channel_create_dialog = None;
            }
            if let Some(sub) = submit {
                shell.handle_channel_create_submission(sub, cx);
            }
            if close {
                cx.notify();
            }
        })
        .detach();
        self.channel_create_dialog = Some(modal);
        cx.notify();
    }

    /// Closes `ChannelCreateDialogModal` cleanly.
    pub fn close_channel_create_dialog(&mut self, cx: &mut Context<Self>) {
        if self.channel_create_dialog.take().is_some() {
            cx.notify();
        }
    }

    fn handle_channel_create_submission(
        &mut self,
        sub: ChannelCreateSubmission,
        cx: &mut Context<Self>,
    ) {
        let local_id = 900_000_000u64.wrapping_add(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64 % 99_999_999)
                .unwrap_or(1),
        );
        let lang = self.active_lang_id().to_string();
        let initials = {
            let derived = derive_initials(&sub.name);
            if derived.is_empty() {
                "G".to_string()
            } else {
                derived
            }
        };
        let av_color = crate::views::app_shell::shell_actions::peer_avatar_color(local_id);

        // Build immediate group cluster avatar briefs from creator + selected members' canonical
        // specs so the sidebar row and stage header match on Frame 0 before the server round-trip.
        let mut initial_briefs: Vec<crate::components::avatar::ChannelAgentBrief> = Vec::new();
        if let Some(my_uid) = self.session_sync.user_id.filter(|&u| u > 0) {
            let my_name = self.nav_rail.read(cx).account_name.clone();
            let my_photo = self.resolve_user_custom_avatar_url(my_uid, None);
            initial_briefs.push(crate::components::avatar::canonical_user_avatar_brief(
                my_uid,
                &my_name,
                self.session_sync.username.as_deref(),
                my_photo,
            ));
        }
        for &uid in &sub.member_user_ids {
            if Some(uid) == self.session_sync.user_id {
                continue;
            }
            if let Some(fb) = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|b| b.bot_user_id > 0 && b.bot_user_id as u64 == uid)
            {
                initial_briefs.push(crate::components::avatar::canonical_bot_avatar_brief(
                    uid,
                    &fb.agent_id,
                    &fb.avatar_shape,
                    &fb.avatar_color,
                    None,
                ));
            } else if let Some(c) = self
                .session_sync
                .contacts_list
                .iter()
                .find(|c| c.user_id == uid)
            {
                let cname = format!(
                    "{} {}",
                    c.first_name.trim(),
                    c.last_name.as_deref().unwrap_or("").trim()
                )
                .trim()
                .to_string();
                initial_briefs.push(crate::components::avatar::canonical_user_avatar_brief(
                    uid,
                    &cname,
                    c.username.as_deref(),
                    None,
                ));
            } else if uid > 0 {
                initial_briefs.push(crate::components::avatar::canonical_user_avatar_brief(
                    uid,
                    "",
                    None,
                    None,
                ));
            }
        }
        let briefs_for_stage = initial_briefs.clone();

        // Optimistically insert and select the new group dialog so the UI responds immediately
        // and `dispatch_create_group` can promote `local_id -> server_chat_id` seamlessly.
        let optimistic_dialog = DialogItemModel {
            id: local_id,
            peer_name: sub.name.clone(),
            avatar_initials: initials.clone(),
            avatar_color: av_color,
            last_message: tr_str(&lang, "正在创建群聊…", "Creating channel…").to_string(),
            timestamp: tr_str(&lang, "刚刚", "Just now").to_string(),
            unread_count: 0,
            is_muted: false,
            is_pinned: false,
            is_online: false,
            typing_indicator: None,
            delivery_status: DialogDeliveryStatus::Sending,
            folder: "Groups".to_string(),
        };
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.dialogs.retain(|d| d.id != local_id);
            sb.dialogs.insert(0, optimistic_dialog);
            sb.group_chat_ids.insert(local_id);
            if !initial_briefs.is_empty() {
                sb.group_member_briefs.insert(local_id, initial_briefs);
            }
            sb.active_chat_id = Some(local_id);
            sb.recompute_folder_badges();
            sb_cx.notify();
        });
        self.stage.update(cx, |st, st_cx| {
            st.set_chat(local_id, &sub.name, "group", &initials, av_color);
            st.is_group_chat = true;
            if !briefs_for_stage.is_empty() {
                st.set_group_member_briefs(briefs_for_stage);
            }
            st_cx.notify();
        });

        let req = PendingCreateGroupRequest {
            local_dialog_id: local_id,
            title: sub.name.clone(),
            member_ids: sub.member_user_ids,
            member_usernames: sub.member_usernames,
            about: sub.instructions,
            lead_user_id: sub.lead_user_id,
        };
        if self.is_authenticated && self.session_sync.session_token.is_some() {
            self.dispatch_create_group(req, cx);
            self.show_toast(
                format!(
                    "{}: {}",
                    tr_str(&lang, "正在创建群聊", "Creating channel"),
                    sub.name
                ),
                2000,
                cx,
            );
        } else {
            self.show_toast(
                tr_str(&lang, "请先登录后再创建群聊", "Sign in to create a channel").to_string(),
                2600,
                cx,
            );
        }
    }

    fn sync_sidebar_nav_flags(&mut self, cx: &mut Context<Self>) {
        let can_back = self.chat_nav_history.can_back();
        let can_fwd = self.chat_nav_history.can_forward();
        self.sidebar.update(cx, |sb, scx| {
            if sb.can_navigate_back != can_back || sb.can_navigate_forward != can_fwd {
                sb.can_navigate_back = can_back;
                sb.can_navigate_forward = can_fwd;
                scx.notify();
            }
        });
    }

    /// Steps backward (`delta = -1`, `Cmd+[`) or forward (`delta = 1`, `Cmd+]`) through visited chats.
    pub fn navigate_chat_history(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(target_chat_id) = self.chat_nav_history.step(delta) else {
            return;
        };
        self.chat_nav_suppress_push = true;
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sidebar.update(cx, |sb, scx| {
            sb.select_dialog_from_user(target_chat_id);
            scx.notify();
        });
        self.chat_nav_suppress_push = false;
        self.sync_sidebar_nav_flags(cx);
        cx.notify();
    }

    /// Collects live cross-domain search candidates across all 7 OpenBot `GlobalSearch` sections.
    pub fn collect_global_search_items(&self, cx: &App) -> Vec<GlobalSearchResultItem> {
        let lang = self.active_lang_id();
        let mut out = Vec::new();

        // 1 & 2: Agents & Channels from live sidebar dialogs
        let sb = self.sidebar.read(cx);
        let mut dialog_names = std::collections::HashMap::new();
        let mut dialog_avatar_tokens = std::collections::HashMap::new();
        for d in &sb.dialogs {
            dialog_names.insert(d.id, d.peer_name.clone());
            let is_channel = sb.channel_chat_ids.contains(&d.id) || d.folder == "Channels";
            let is_group = !is_channel
                && (sb.group_chat_ids.contains(&d.id)
                    || d.folder == "Groups"
                    || d.folder == "Work");
            let is_bot =
                !is_channel && !is_group && (sb.bot_ids.contains(&d.id) || d.folder == "Bots");
            let section = if is_bot {
                GlobalSearchSectionKind::Agents
            } else {
                GlobalSearchSectionKind::Channels
            };
            let peer_uid = self
                .session_sync
                .rich_chats_by_id
                .get(&d.id)
                .and_then(|rc| rc.peer_user_id)
                .or_else(|| self.session_sync.chat_peer_user_ids.get(&d.id).copied());
            let avatar_seed = if is_bot {
                self.resolve_bot_avatar_spec(d.id, peer_uid, &sb)
                    .map(|(seed, shape, color)| {
                        Self::encode_global_search_bot_avatar(&seed, &shape, &color)
                    })
                    .unwrap_or_else(|| format!("bot-{}", d.id))
            } else {
                format!("bot-{}", d.id)
            };
            dialog_avatar_tokens.insert(d.id, avatar_seed.clone());
            out.push(GlobalSearchResultItem {
                id: format!("chat:{}:{}", d.id, if is_bot { "1" } else { "0" }),
                section,
                title: d.peer_name.clone(),
                subtitle: d.last_message.clone(),
                badge: (!d.timestamp.is_empty()).then(|| d.timestamp.clone()),
                avatar_seed: Some(avatar_seed),
                shortcut_hint: None,
            });
        }

        // 3 & 4: Recent Messages & Files from hydrated stage chat_histories
        let stage = self.stage.read(cx);
        let mut msg_count = 0usize;
        let mut file_count = 0usize;
        for (&cid, history) in &stage.chat_histories {
            let peer = dialog_names
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| format!("Chat #{cid}"));
            let msg_avatar = dialog_avatar_tokens
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| format!("bot-{cid}"));
            for m in history.iter().rev().take(12) {
                match &m.content {
                    MessageContent::Text { text, .. } => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if msg_count < 60 {
                            msg_count += 1;
                            out.push(GlobalSearchResultItem {
                                id: format!("msg:{cid}:{}", m.id),
                                section: GlobalSearchSectionKind::Messages,
                                title: peer.clone(),
                                subtitle: trimmed.to_string(),
                                badge: (!m.timestamp.is_empty()).then(|| m.timestamp.clone()),
                                avatar_seed: Some(msg_avatar.clone()),
                                shortcut_hint: None,
                            });
                        }
                    }
                    MessageContent::Media { url, caption, .. } => {
                        if file_count < 30 {
                            file_count += 1;
                            let title = url
                                .rsplit('/')
                                .next()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(peer.as_str())
                                .to_string();
                            out.push(GlobalSearchResultItem {
                                id: format!("file:{cid}:{}", m.id),
                                section: GlobalSearchSectionKind::Files,
                                title,
                                subtitle: caption.clone().unwrap_or_else(|| peer.clone()),
                                badge: (!m.timestamp.is_empty()).then(|| m.timestamp.clone()),
                                avatar_seed: None,
                                shortcut_hint: None,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }

        // 5: Live Routines from Bot Fusion snapshot
        for r in &self.bot_fusion.snapshot.routines {
            out.push(GlobalSearchResultItem {
                id: format!("routine:{}", r.id),
                section: GlobalSearchSectionKind::Routines,
                title: r.name.clone(),
                subtitle: if r.instruction.is_empty() {
                    r.schedule_label.clone()
                } else {
                    r.instruction.clone()
                },
                badge: Some(r.schedule_label.clone()),
                avatar_seed: None,
                shortcut_hint: None,
            });
        }

        // 6: Quick Actions
        let actions = [
            (
                "action:new_agent",
                tr_str(lang, "新建助手", "New Agent"),
                tr_str(lang, "打开助手创建工作室", "Open Create Agent Studio"),
            ),
            (
                "action:new_group",
                tr_str(lang, "新建群聊", "New Group"),
                tr_str(lang, "创建多人或智能体群组", "Create a new group chat"),
            ),
            (
                "action:new_folder",
                tr_str(lang, "新建分组", "New Section"),
                tr_str(lang, "管理聊天分组标签", "Manage sidebar chat folders"),
            ),
            (
                "action:toggle_theme",
                tr_str(lang, "切换深浅外观", "Toggle Theme"),
                tr_str(
                    lang,
                    "在深色与浅色主题间切换",
                    "Switch between dark and light theme",
                ),
            ),
            (
                "action:toggle_lang",
                tr_str(lang, "切换界面语言", "Switch Language"),
                tr_str(
                    lang,
                    "在中文与 English 间切换",
                    "Toggle Chinese / English locale",
                ),
            ),
        ];
        for (id, title, sub) in actions {
            out.push(GlobalSearchResultItem {
                id: id.to_string(),
                section: GlobalSearchSectionKind::Actions,
                title: title.to_string(),
                subtitle: sub.to_string(),
                badge: None,
                avatar_seed: None,
                shortcut_hint: None,
            });
        }

        // 7: Settings shortcuts
        let settings_entries = [
            (
                "setting:main",
                tr_str(lang, "通用设置", "General Settings"),
                tr_str(lang, "应用偏好与账号设置", "Preferences & account"),
            ),
            (
                "setting:billing",
                tr_str(lang, "订阅与账单", "Subscription & Billing"),
                tr_str(
                    lang,
                    "Fabushi Go 方案、预充额度、发票与预算",
                    "Fabushi Go plans, credits, invoices & budgets",
                ),
            ),
            (
                "setting:chat",
                tr_str(lang, "外观与主题", "Appearance & Chat"),
                tr_str(
                    lang,
                    "主题、缩放与消息样式",
                    "Theme, scale, and chat layout",
                ),
            ),
            (
                "setting:folders",
                tr_str(lang, "聊天分组", "Chat Folders"),
                tr_str(lang, "管理侧边栏标签页", "Manage sidebar folder tabs"),
            ),
            (
                "setting:ai_providers",
                tr_str(lang, "AI 模型提供商", "AI Providers"),
                tr_str(
                    lang,
                    "配置模型密钥与默认模型",
                    "Configure model providers & keys",
                ),
            ),
            (
                "setting:privacy",
                tr_str(lang, "隐私与安全", "Privacy & Security"),
                tr_str(
                    lang,
                    "密码锁、会话与加密",
                    "Passcode, sessions & encryption",
                ),
            ),
            (
                "setting:shortcuts",
                tr_str(lang, "键盘快捷键", "Keyboard Shortcuts"),
                tr_str(
                    lang,
                    "查看全局快捷键列表",
                    "View desktop keyboard shortcuts",
                ),
            ),
        ];
        for (id, title, sub) in settings_entries {
            out.push(GlobalSearchResultItem {
                id: id.to_string(),
                section: GlobalSearchSectionKind::Settings,
                title: title.to_string(),
                subtitle: sub.to_string(),
                badge: None,
                avatar_seed: None,
                shortcut_hint: None,
            });
        }

        out
    }

    /// Opens the floating `GlobalSearchModal` (`Cmd/Ctrl+K`) populated with live items.
    pub fn open_global_search_palette(
        &mut self,
        initial_tab: Option<GlobalSearchTab>,
        cx: &mut Context<Self>,
    ) {
        let modal_blocked = self.modal_container.read(cx).is_modal_active()
            || self.overlays.whats_new.open
            || self.usage_dialog.is_some()
            || self.channel_create_dialog.is_some()
            || self.is_publish_review_modal_active(cx)
            || self.miniapps.pending_miniapp_confirm.is_some();
        let mut guard_state = crate::views::openbot::agent_studio::GlobalSearchState::new(false);
        if !guard_state.try_open_palette(modal_blocked) {
            return;
        }
        self.occlude_browser_for_overlay(cx);
        self.ime.clear_preedit();
        self.sidebar.update(cx, |sb, scx| {
            let changed = sb.close_openbot_popovers() || sb.is_account_popover_open;
            sb.is_account_popover_open = false;
            if changed {
                scx.notify();
            }
        });
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.close_popovers() {
                scx.notify();
            }
        });

        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let items = self.collect_global_search_items(cx);
        let modal = cx.new(|mcx| {
            let mut m = GlobalSearchModal::new(pal, lang, mcx);
            if let Some(tab) = initial_tab {
                m.state.active_tab = tab;
            }
            m.set_items(items);
            m
        });
        cx.observe(&modal, |shell, ent, cx| {
            let (act, close, remote_req) = ent.update(cx, |m, _| {
                (
                    m.take_pending_activate(),
                    m.take_pending_close(),
                    m.take_pending_remote_search(),
                )
            });
            if close {
                shell.global_search_modal = None;
            }
            if let Some(hit) = act {
                shell.handle_global_search_activation(hit, cx);
            }
            if !close {
                if let Some((seq, query)) = remote_req {
                    shell.dispatch_global_search_remote(ent.clone(), seq, query, cx);
                }
            }
            if close {
                cx.notify();
            }
        })
        .detach();
        self.global_search_modal = Some(modal);
        cx.notify();
    }

    fn dispatch_global_search_remote(
        &mut self,
        modal: Entity<GlobalSearchModal>,
        seq: u64,
        query: String,
        cx: &mut Context<Self>,
    ) {
        let local_items = self.collect_global_search_items(cx);
        let Some(fence) = self.capture_client_fence() else {
            modal.update(cx, |m, mcx| {
                m.apply_remote_results(seq, local_items, mcx);
            });
            return;
        };
        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak_shell, app).await {
                return;
            }
            let trimmed_q = query.trim();
            let hashtag_opt = trimmed_q
                .strip_prefix('#')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let req = gpui_telegram_client::net::m2_dtos::UnifiedSearchQuery {
                q: if hashtag_opt.is_some() {
                    String::new()
                } else {
                    query.clone()
                },
                hashtag: hashtag_opt,
                include_public: true,
                limit: Some(40),
                ..Default::default()
            };
            let res = fence.client.search_unified_extended(&req).await;
            let _ = weak_shell.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(resp) => {
                        let mut merged = local_items;
                        for hit in resp.results {
                            let id = format!("msg:{}:{}", hit.chat_id, hit.message_id);
                            if !merged.iter().any(|existing| existing.id == id) {
                                let title = if hit.title.trim().is_empty() {
                                    format!("Chat #{}", hit.chat_id)
                                } else {
                                    hit.title
                                };
                                merged.push(GlobalSearchResultItem {
                                    id,
                                    section: crate::views::openbot::agent_studio::GlobalSearchSectionKind::Messages,
                                    title,
                                    subtitle: hit.snippet,
                                    badge: None,
                                    avatar_seed: None,
                                    shortcut_hint: None,
                                });
                            }
                        }
                        for hit in resp.hits {
                            let id = format!("msg:{}:{}", hit.chat_id, hit.message_id);
                            if !merged.iter().any(|existing| existing.id == id) {
                                let cid_u64 = u64::try_from(hit.chat_id).unwrap_or(0);
                                let title = shell
                                    .sidebar
                                    .read(cx)
                                    .dialogs
                                    .iter()
                                    .find(|d| d.id == cid_u64)
                                    .map(|d| d.peer_name.clone())
                                    .unwrap_or_else(|| format!("Chat #{}", hit.chat_id));
                                let subtitle = if !hit.text.trim().is_empty() {
                                    hit.text
                                } else {
                                    hit.snippet_html
                                };
                                merged.push(GlobalSearchResultItem {
                                    id,
                                    section: crate::views::openbot::agent_studio::GlobalSearchSectionKind::Messages,
                                    title,
                                    subtitle,
                                    badge: None,
                                    avatar_seed: None,
                                    shortcut_hint: None,
                                });
                            }
                        }
                        for peer in resp.public_peers {
                            let uname = peer.username.clone().unwrap_or_default();
                            let (id, section) = if peer.is_bot {
                                (
                                    format!("peer:bot:{}:{uname}", peer.peer_id),
                                    crate::views::openbot::agent_studio::GlobalSearchSectionKind::Agents,
                                )
                            } else if peer.kind.eq_ignore_ascii_case("user") {
                                (
                                    format!("peer:user:{}:{uname}", peer.peer_id),
                                    crate::views::openbot::agent_studio::GlobalSearchSectionKind::Channels,
                                )
                            } else {
                                (
                                    format!("peer:chat:{}:{uname}", peer.peer_id),
                                    crate::views::openbot::agent_studio::GlobalSearchSectionKind::Channels,
                                )
                            };
                            if !merged.iter().any(|existing| existing.id == id) {
                                let title = if !peer.title.trim().is_empty() {
                                    peer.title
                                } else if !uname.is_empty() {
                                    format!("@{uname}")
                                } else {
                                    format!("Peer #{}", peer.peer_id)
                                };
                                let subtitle = match (
                                    (!uname.is_empty()).then_some(uname.as_str()),
                                    peer.about.as_deref().filter(|s| !s.trim().is_empty()),
                                ) {
                                    (Some(u), Some(a)) => format!("@{u} · {a}"),
                                    (Some(u), None) => format!("@{u}"),
                                    (None, Some(a)) => a.to_string(),
                                    (None, None) => peer.kind,
                                };
                                merged.push(GlobalSearchResultItem {
                                    id,
                                    section,
                                    title,
                                    subtitle,
                                    badge: peer.is_verified.then(|| "✓".to_string()),
                                    avatar_seed: None,
                                    shortcut_hint: None,
                                });
                            }
                        }
                        modal.update(cx, |m, mcx| {
                            m.apply_remote_results(seq, merged, mcx);
                        });
                    }
                    Err(err) => {
                        modal.update(cx, |m, mcx| {
                            m.fail_remote_search(seq, err.to_string(), mcx);
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Closes `GlobalSearchModal` cleanly.
    pub fn close_global_search_palette(&mut self, cx: &mut Context<Self>) {
        if self.global_search_modal.take().is_some() {
            cx.notify();
        }
    }

    /// Toggles `GlobalSearchModal`, optionally jumping to a specific tab (`Cmd+Shift+E` -> `Files`).
    pub fn toggle_global_search_palette(
        &mut self,
        initial_tab: Option<GlobalSearchTab>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref existing) = self.global_search_modal {
            if let Some(tab) = initial_tab {
                if existing.read(cx).state.active_tab != tab {
                    existing.update(cx, |m, mcx| {
                        m.state.active_tab = tab;
                        m.state.selected_index = 0;
                        mcx.notify();
                    });
                    return;
                }
            }
            self.close_global_search_palette(cx);
        } else {
            self.open_global_search_palette(initial_tab, cx);
        }
    }

    /// Opens the unified Fabushi `⌘K` / `⌘P` Command Palette (`OC-F34`), registering it on `overlay_stack`.
    pub fn open_command_palette(&mut self, scope: PaletteScope, cx: &mut Context<Self>) {
        self.close_global_search_palette(cx);
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let sessions: Vec<(String, String)> = self
            .sidebar
            .read(cx)
            .dialogs
            .iter()
            .take(32)
            .map(|d| (d.id.to_string(), d.peer_name.clone()))
            .collect();
        let point_hint = self.point_and_chat.hotkey_status.display_label.clone();
        let entity = cx.new(|pcx| {
            let mut palette = UnifiedCommandPalette::new(pal, lang, pcx);
            palette.state.sync_sessions(&sessions);
            if !point_hint.trim().is_empty() {
                palette.state.set_point_and_chat_shortcut_hint(point_hint);
            }
            palette.state.open(scope);
            palette
        });
        cx.subscribe(&entity, |shell, _ent, action: &CommandPaletteAction, cx| {
            shell.handle_command_palette_action(action.clone(), cx);
        })
        .detach();
        self.overlay_stack.activate("command_palette");
        self.command_palette = Some(entity);
        cx.notify();
    }

    /// Closes the unified Fabushi Command Palette cleanly and removes it from `overlay_stack`.
    pub fn close_command_palette(&mut self, cx: &mut Context<Self>) {
        self.overlay_stack.deactivate("command_palette");
        if self.command_palette.take().is_some() {
            cx.notify();
        }
    }

    /// Toggles the unified Fabushi Command Palette on the requested scope.
    pub fn toggle_command_palette(&mut self, scope: PaletteScope, cx: &mut Context<Self>) {
        if let Some(ref existing) = self.command_palette {
            if existing.read(cx).state.scope != scope {
                existing.update(cx, |p, pcx| {
                    p.state.set_scope(scope);
                    pcx.notify();
                });
                cx.notify();
                return;
            }
            self.close_command_palette(cx);
        } else {
            self.open_command_palette(scope, cx);
        }
    }

    /// Executes an action emitted by the unified Fabushi Command Palette.
    pub fn handle_command_palette_action(
        &mut self,
        action: CommandPaletteAction,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(cx);
        match action {
            CommandPaletteAction::Close => {}
            CommandPaletteAction::PointAndChat => {
                self.trigger_point_and_chat(None, cx);
            }
            CommandPaletteAction::ToggleAutoAccept => {
                let _ = self.toggle_auto_accept_shortcut(cx);
            }
            CommandPaletteAction::OpenSettings { .. } => {
                self.navigate_settings_to(SettingsSectionType::Main, cx);
            }
            CommandPaletteAction::OpenProviderConnect { .. } => {
                self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
            }
            CommandPaletteAction::OpenBilling { target } => {
                let tab = match target.as_str() {
                    "credits" | "topup" | "invoices" | "redeem" => {
                        BillingCenterTab::CreditsAndInvoices
                    }
                    "keys" | "api_keys" | "budgets" => BillingCenterTab::KeysAndBudgets,
                    _ => BillingCenterTab::Plans,
                };
                self.open_billing_center(tab, cx);
            }
            CommandPaletteAction::OpenUsageDialog => {
                self.open_live_usage_dialog(cx);
            }
            CommandPaletteAction::OpenSession { session_id, .. } => {
                if let Ok(cid) = session_id.parse::<u64>() {
                    self.active_panel = ActiveWorkspacePanel::Chats;
                    self.open_or_select_chat(cid, None, false, cx);
                    self.reclaim_on_tab_switch_or_close();
                    self.persist_workspace_tab_session_now(cx);
                }
            }
            CommandPaletteAction::QuickOpenFile { .. }
            | CommandPaletteAction::ExecuteCommand { .. } => {}
        }
        cx.notify();
    }

    /// Returns the highest-priority Escape target according to `opencode_core::OverlayStack`.
    pub fn overlay_stack_top_escape_target(&self) -> Option<&str> {
        self.overlay_stack.active_top_escape_target()
    }

    /// Starts the 400ms `Mod`-hold `1..=9` tab hint timer (`MOD_HOLD_TAB_HINT_DELAY_MS = 400`).
    pub fn begin_mod_hold_tab_hints(&mut self, now_ms: u64) {
        self.tab_hint_state.threshold_ms = MOD_HOLD_TAB_HINT_DELAY_MS;
        self.tab_hint_state.on_mod_pressed(now_ms);
    }

    /// Advances the 400ms `Mod`-hold clock and reveals `tab_hints_visible` once 400ms elapses.
    pub fn tick_mod_hold_tab_hints(&mut self, now_ms: u64, cx: &mut Context<Self>) -> bool {
        let changed = self.tab_hint_state.tick(now_ms);
        if changed {
            cx.notify();
        }
        changed
    }

    /// Cancels `Mod`-hold tab hints immediately on modifier release (including before 400ms).
    pub fn cancel_tab_hints(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self.tab_hint_state.cancel_tab_hints();
        if changed {
            cx.notify();
        }
        changed
    }

    /// Marks streaming/animation activity started on `MemorySweepMachine` (30s active cadence).
    pub fn notify_memory_sweep_activity_started(&mut self, now_ms: u64) -> Option<u64> {
        let _ = self
            .memory_sweep
            .step(MemorySweepEvent::ActivityStarted { now_ms });
        self.memory_sweep.next_wake_at_ms()
    }

    /// Marks activity stopped on `MemorySweepMachine`; rested state schedules zero idle wakes.
    pub fn notify_memory_sweep_activity_stopped(&mut self, settle_reclaim: bool) {
        let effect = self
            .memory_sweep
            .step(MemorySweepEvent::ActivityStopped { settle_reclaim });
        if effect == MemorySweepEffect::ReclaimQuiet {
            self.reclaim_quiet();
        }
        debug_assert_eq!(self.memory_sweep.state(), &MemorySweepState::Rested);
    }

    /// Advances the 30s quiet `MemorySweepMachine` timer and runs quiet reclamation when due.
    pub fn tick_memory_sweep(&mut self, now_ms: u64) -> bool {
        let effect = self.memory_sweep.step(MemorySweepEvent::Tick { now_ms });
        if effect == MemorySweepEffect::ReclaimQuiet {
            self.reclaim_quiet();
            return true;
        }
        false
    }

    /// Runs immediate lightweight resource reclamation on tab switch or tab close (`OC-F35`).
    pub fn reclaim_on_tab_switch_or_close(&mut self) {
        let effect = self.memory_sweep.step(MemorySweepEvent::TabSwitched);
        if effect == MemorySweepEffect::ReclaimQuiet {
            self.trim_caches();
            self.reclaim_quiet();
        }
    }

    /// Trims transient UI/history caches quietly without blocking render frames.
    pub fn trim_caches(&mut self) {
        self.tab_hint_state.hide_tab_hints();
    }

    /// Performs quiet memory sweep reclamation without stalling active UI interaction.
    pub fn reclaim_quiet(&mut self) {
        if self.command_palette.is_none() {
            self.overlay_stack.deactivate("command_palette");
        }
    }

    /// Flushes the crash-safe composer [`DraftJournal`] on lifecycle hide/close/session switch.
    pub fn flush_draft_journal_on_lifecycle(
        &mut self,
        reason: FlushReason,
        cx: &mut Context<Self>,
    ) {
        let _ = self.draft_journal.flush_now(reason);
        self.composer.update(cx, |c, _| {
            let _ = c.flush_draft_journal(reason);
        });
    }

    /// Preserves the exact `(session_id, anchor_key, scroll_y)` reading anchor across narrow `< 768px` resizes.
    pub fn preserve_reading_anchor_on_narrow_resize(
        &mut self,
        viewport_width_px: f32,
        session_id: impl Into<String>,
        anchor_key: impl Into<String>,
        scroll_y: f32,
    ) {
        if viewport_width_px < 768.0 {
            self.last_reading_anchor = Some(ShellReadingAnchor {
                session_id: session_id.into(),
                anchor_key: anchor_key.into(),
                scroll_y,
            });
        }
    }

    /// Safe `Ctrl+B` background detach hook: strictly no-op when `!can_background`.
    pub fn try_background_active_work(
        &mut self,
        can_background: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !can_background {
            return false;
        }
        self.enqueue_localized_toast(
            "已将当前运行任务转入后台",
            "Moved running task to background",
            1800,
            cx,
        );
        cx.notify();
        true
    }

    /// Applies a named Fabushi lazy multi-theme preset from `views::theme::ThemeRegistry`.
    pub fn apply_theme_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let reg = global_theme_registry();
        let prefer_dark = self.theme_state.theme_mode.is_dark();
        let preset = reg.get_or_default(preset_id, prefer_dark);
        let pal = preset.to_tdesktop_palette(
            self.preferences.appearance.font_size.max(11),
            self.theme_state.bubble_radius_px,
        );
        self.active_theme_preset_id = preset.id;
        self.theme_state.palette = pal;
        self.theme_state.theme_mode = pal.mode;
        self.sync_theme_and_locale_to_views(cx);
        cx.notify();
    }

    fn handle_global_search_activation(
        &mut self,
        item: GlobalSearchResultItem,
        cx: &mut Context<Self>,
    ) {
        if let Some(rest) = item.id.strip_prefix("chat:") {
            let mut parts = rest.split(':');
            if let Some(cid) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                let is_bot = parts.next() == Some("1");
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.open_or_select_chat(cid, Some(item.title), is_bot, cx);
                cx.notify();
            }
        } else if let Some(rest) = item
            .id
            .strip_prefix("msg:")
            .or_else(|| item.id.strip_prefix("file:"))
        {
            let mut parts = rest.split(':');
            if let Some(cid) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                let mid = parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                self.active_panel = ActiveWorkspacePanel::Chats;
                if mid > 0 {
                    self.jump_to_chat_message(cid, mid, Some(item.title), false, cx);
                } else {
                    self.open_or_select_chat(cid, Some(item.title), false, cx);
                }
                cx.notify();
            }
        } else if let Some(rest) = item.id.strip_prefix("peer:bot:") {
            let mut parts = rest.splitn(2, ':');
            let _pid = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let uname = parts.next().unwrap_or("").trim();
            self.active_panel = ActiveWorkspacePanel::Chats;
            if !uname.is_empty() {
                self.open_bot_chat_by_username(uname, cx);
            } else {
                self.open_bot_chat_by_username(&item.title, cx);
            }
            cx.notify();
        } else if let Some(rest) = item.id.strip_prefix("peer:chat:") {
            let mut parts = rest.splitn(2, ':');
            if let Some(cid) = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&c| c > 0)
            {
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.open_or_select_chat(cid, Some(item.title), false, cx);
                cx.notify();
            }
        } else if let Some(rest) = item.id.strip_prefix("peer:user:") {
            let mut parts = rest.splitn(2, ':');
            let uid = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let uname = parts.next().unwrap_or("").trim();
            self.active_panel = ActiveWorkspacePanel::Chats;
            if uid > 0 {
                let title = item.title.clone();
                let req = gpui_telegram_proto::contracts::CreateChatRequest {
                    title: title.clone(),
                    chat_type: Some(serde_json::json!(0)),
                    peer_user_id: Some(uid),
                    ..Default::default()
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .create_chat_with_token(&f.token, f.client_epoch, &req)
                            .await
                    },
                    move |s, res, cx| {
                        if let Ok(created) = res {
                            if let Ok(cid) = u64::try_from(created.chat_id) {
                                s.open_or_select_chat(cid, Some(title), false, cx);
                            }
                            s.refresh_chats(cx);
                        }
                    },
                );
            } else if !uname.is_empty() {
                self.handle_deep_link(&format!("tg://resolve?domain={uname}"), cx);
            }
            cx.notify();
        } else if item.id.starts_with("routine:") {
            self.open_openbot_workspace(cx);
        } else {
            match item.id.as_str() {
                "action:new_agent" => self.open_fabushi_creator_modal(cx),
                "action:new_group" => {
                    if self.theme_state.palette.is_apple_style() {
                        self.open_channel_create_dialog(cx);
                    } else {
                        let title =
                            tr_str(self.active_lang_id(), "新建群聊", "New Group").to_string();
                        self.open_modal_dialog(title, ModalDialogKind::NewGroup, 420.0, 520.0, cx);
                    }
                }
                "action:new_folder" => self.navigate_settings_to(SettingsSectionType::Folders, cx),
                "action:toggle_theme" => {
                    self.nav_rail.update(cx, |r, rcx| {
                        r.theme_toggle_requested = true;
                        rcx.notify();
                    });
                }
                "action:toggle_lang" => self.toggle_language(cx),
                _ => {
                    if let Some(sec) =
                        SettingsRouter::resolve_global_search_settings_section(&item.id)
                    {
                        self.navigate_settings_to(sec, cx);
                        self.settings_router.update(cx, |r, rcx| {
                            let _ = r.open_from_global_search_hit(&item);
                            rcx.notify();
                        });
                    }
                }
            }
        }
    }

    /// Root-level unclipped `...` `RailMoreMenu` popover (`left: 58px`, `top: 46px`, `w: 232px`).
    fn render_rail_more_menu_overlay(&self, vp_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let ob = self.theme_state.palette.openbot_palette();
        let lang = self.active_lang_id().to_string();
        let effective_vp_h = if vp_h > 0.0 { vp_h } else { 720.0 };
        let (pinned, active_dest, hovered_row, rail_layout) = {
            let rail = self.apple_sidebar.read(cx);
            (
                rail.pinned_sections.clone(),
                rail.active_rail_destination(),
                rail.hovered_more_row,
                rail.compute_layout(effective_vp_h),
            )
        };
        let surface_bg = ob.bg_surface();
        let border_col = ob.border_strong_hairline();
        let hover_bg = ob.bg_control_hover();
        let active_bg = ob.bg_control_active();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();

        let mut card = div()
            .id("rail-more-menu-card")
            .absolute()
            .left(px(rail_layout.more_menu_left_px))
            .top(px(46.0))
            .w(px(232.0))
            .max_h(px((effective_vp_h - 62.0).max(200.0)))
            .overflow_y_scroll()
            .rounded(px(14.0))
            .bg(surface_bg)
            .border_1()
            .border_color(border_col)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for sec in PINNABLE_SECTIONS {
            let is_active = active_dest == Some(sec);
            let is_pinned = pinned.contains(&sec);
            let is_hovered = hovered_row == Some(sec);
            let row_id = SharedString::from(format!("rail-more-row-{}", sec.element_id()));
            let pin_id = SharedString::from(format!("rail-more-pin-{}", sec.element_id()));

            card = card.child(
                div()
                    .id(row_id)
                    .h(px(32.0))
                    .flex_shrink_0()
                    .w_full()
                    .px(px(8.0))
                    .rounded(px(10.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .when(is_active, |el| el.bg(active_bg))
                    .when(!is_active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        this.apple_sidebar.update(cx, |rail, rcx| {
                            if *hovered {
                                if rail.hovered_more_row != Some(sec) {
                                    rail.hovered_more_row = Some(sec);
                                    rcx.notify();
                                }
                            } else if rail.hovered_more_row == Some(sec) {
                                rail.hovered_more_row = None;
                                rcx.notify();
                            }
                        });
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.apple_sidebar.update(cx, |rail, rcx| {
                                rail.select_section(sec, rcx);
                            });
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(9.0))
                            .child(tg_icon_rgba(
                                sec.icon_name(),
                                16.0,
                                if is_active { text_pri } else { text_muted },
                            ))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(text_pri)
                                    .child(sec.localized_label(&lang)),
                            ),
                    )
                    .when(is_pinned || is_hovered, |el| {
                        el.child(
                            div()
                                .id(pin_id)
                                .w(px(26.0))
                                .h(px(26.0))
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_pinned, |p| p.bg(active_bg))
                                .hover(move |s| s.bg(active_bg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.apple_sidebar.update(cx, |rail, rcx| {
                                            rail.toggle_pin(sec, rcx);
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon_rgba(
                                    IconName::Pin,
                                    13.0,
                                    if is_pinned { text_pri } else { text_muted },
                                )),
                        )
                    }),
            );
        }

        div()
            .id("rail-more-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.apple_sidebar.update(cx, |rail, rcx| {
                        if rail.close_popovers() {
                            rcx.notify();
                        }
                    });
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    /// Root-level unclipped `?` `RailHelpMenu` popover (`left: 58px`, `bottom: 92px`, `w: 212px`).
    fn render_rail_help_menu_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let ob = self.theme_state.palette.openbot_palette();
        let lang = self.active_lang_id().to_string();
        let surface_bg = ob.bg_surface();
        let border_col = ob.border_strong_hairline();
        let hover_bg = ob.bg_control_hover();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();

        let version_hint = format!("v{}", crate::app::updater::CURRENT_APP_VERSION);
        let items: [(RailHelpAction, &'static str, &'static str, String); 4] = [
            (
                RailHelpAction::WhatsNew,
                "rail-help-whats-new",
                tr_str(&lang, "新功能", "What's New"),
                version_hint,
            ),
            (
                RailHelpAction::Shortcuts,
                "rail-help-shortcuts",
                tr_str(&lang, "键盘快捷键", "Keyboard Shortcuts"),
                "Cmd+/".to_string(),
            ),
            (
                RailHelpAction::ExportData,
                "rail-help-export-data",
                tr_str(&lang, "导出数据", "Export Data"),
                String::new(),
            ),
            (
                RailHelpAction::About,
                "rail-help-about",
                tr_str(&lang, "关于 Fabushi", "About Fabushi"),
                String::new(),
            ),
        ];

        let mut card = div()
            .id("rail-help-menu-card")
            .absolute()
            .left(px(58.0))
            .bottom(px(92.0))
            .w(px(212.0))
            .rounded(px(14.0))
            .bg(surface_bg)
            .border_1()
            .border_color(border_col)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for (action, id, label, hint) in items {
            card = card.child(
                div()
                    .id(id)
                    .h(px(32.0))
                    .w_full()
                    .px(px(8.0))
                    .rounded(px(10.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.handle_apple_sidebar_event(
                                &AppleSidebarEvent::OpenHelpAction(action),
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .child(label),
                    )
                    .when(!hint.is_empty(), |el| {
                        el.child(div().text_size(px(11.0)).text_color(text_muted).child(hint))
                    }),
            );
        }

        div()
            .id("rail-help-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.apple_sidebar.update(cx, |rail, rcx| {
                        if rail.close_popovers() {
                            rcx.notify();
                        }
                    });
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }
}

#[cfg(test)]
mod top_chrome_avatar_isolation_tests {
    use super::*;

    fn sample_avatar_snapshot() -> TopChromeAvatarSnapshot {
        TopChromeAvatarSnapshot {
            chat_id: Some(777_000),
            peer_user_id: None,
            title: "法布施助手".to_string(),
            subtitle: "online".to_string(),
            initials: "法".to_string(),
            avatar_url: None,
            active_fabushi_bot: None,
            is_bot_chat: true,
            is_group_chat: false,
            group_member_tiles: Vec::new(),
            group_member_briefs: Vec::new(),
            group_header_members: Vec::new(),
            bot_activity_state: "idle".to_string(),
            bot_activity_label: None,
            active_thread_label: None,
            draft_side_chat: false,
            side_chats_open: false,
            profile_popover_open: false,
            hide_center_avatar: false,
            chat_left_px: 288.0,
            chat_width_px: 520.0,
            palette: TdesktopThemePalette::default(),
            lang_id: "zh".to_string(),
        }
    }

    #[std::prelude::v1::test]
    fn test_top_chrome_avatar_host_is_isolated_entity_and_deduplicates_snapshots() {
        // 1. Distinct GPUI Render view type so `window.current_view()` inside `live_avatar.rs`
        //    never resolves to `AppShell`.
        assert_ne!(
            std::any::TypeId::of::<TopChromeAvatarHost>(),
            std::any::TypeId::of::<AppShell>()
        );

        let mut host = TopChromeAvatarHost::new();
        assert!(!host.has_snapshot());

        let probe = std::rc::Rc::new(std::cell::Cell::new(None));
        let snap = sample_avatar_snapshot();
        assert!(host.sync_snapshot_for_render(Some(snap.clone()), Some(probe.clone())));
        assert!(host.has_snapshot());
        assert!(host.matches_probe(&probe));

        // 2. Identical snapshot/probe is a strict no-op (zero redraw/allocation churn).
        assert!(!host.sync_snapshot_for_render(Some(snap.clone()), Some(probe.clone())));
        assert!(snap.matches_borrowed(
            Some(777_000),
            None,
            "法布施助手",
            "online",
            "法",
            None,
            None,
            true,
            false,
            &[],
            &[],
            &[],
            "idle",
            None,
            None,
            false,
            false,
            false,
            false,
            288.2, // within 0.5px tolerance
            520.1,
            &TdesktopThemePalette::default(),
            "zh",
        ));

        // 3. Meaningful prop transitions (activity state, width, hide) trigger sync cleanly.
        assert!(!snap.matches_borrowed(
            Some(777_000),
            None,
            "法布施助手",
            "online",
            "法",
            None,
            None,
            true,
            false,
            &[],
            &[],
            &[],
            "thinking",
            Some("正在思考"),
            None,
            false,
            false,
            false,
            false,
            288.0,
            520.0,
            &TdesktopThemePalette::default(),
            "zh",
        ));
        assert!(host.sync_snapshot_for_render(None, None));
        assert!(!host.has_snapshot());
        assert!(!host.sync_snapshot_for_render(None, None));

        // 4. Architecture invariant: `render_muse_top_chrome_floating_avatar(` is invoked inside
        //    `impl Render for TopChromeAvatarHost` and NEVER directly inside `impl Render for AppShell`.
        let src = include_str!("shell.rs");
        let app_shell_render_start = src
            .find("impl Render for AppShell")
            .expect("impl Render for AppShell present");
        let app_shell_render_end = src[app_shell_render_start..]
            .find("\nimpl AppShell {")
            .map(|off| app_shell_render_start + off)
            .unwrap_or(src.len());
        let app_shell_render_body = &src[app_shell_render_start..app_shell_render_end];
        assert!(
            app_shell_render_body.contains("self.top_chrome_avatar.clone()"),
            "AppShell::render must mount isolated Entity<TopChromeAvatarHost>"
        );
        assert!(
            !app_shell_render_body.contains("render_muse_top_chrome_floating_avatar("),
            "AppShell::render must NOT call render_muse_top_chrome_floating_avatar directly"
        );
        assert!(
            !app_shell_render_body.contains(".filter(|p| p.is_file())"),
            "AppShell::render must NOT run per-render disk stat() after TTL-cached lookup_local_media_path"
        );
    }
}

