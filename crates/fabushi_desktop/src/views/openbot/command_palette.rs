//! Unified Fabushi `⌘K` / `⌘P` Command Palette & 400ms `Mod`-hold `1..9` Tab Hint Overlay (`OC-F34`).
//!
//! Single cohesive command, session, quick-open, provider, and billing palette backed by:
//! - [`opencode_core::CommandRegistry`] + [`opencode_core::fuzzy_score`] (zero regex panics)
//! - [`opencode_core::OverlayStack`] for deterministic paint, key-dispatch, and Escape ordering
//! - [`opencode_core::DialogSize::Large`] (`680x600`) standardized closed modal preset
//! - [`ModHoldTabHintState`] implementing the 400ms `Mod`-hold `1..=9` tab hint overlay with
//!   clean early-release cancellation.

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::openbot::agent_studio::{
    GlobalSearchResultItem, GlobalSearchSectionKind, GlobalSearchState, GlobalSearchTab,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use opencode_core::{
    CommandEntry, CommandMatch, CommandRegistry, CompiledOverlayStack, DialogSize, EscapeBand,
    HostOs, KeyBand, KeyBind, Keymap, OverlaySpec, OverlayStack, VisualLayer, fuzzy_score,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Delay in milliseconds before holding `Mod` (`Cmd` / `Ctrl`) reveals `1..=9` tab hints.
pub const MOD_HOLD_TAB_HINT_DELAY_MS: u64 = 400;

/// Unified scopes exposed by the Fabushi `⌘K` / `⌘P` Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PaletteScope {
    #[default]
    All,
    Sessions,
    Commands,
    Archived,
    QuickOpen,
    Providers,
    Billing,
}

impl PaletteScope {
    /// Canonical ordered list of all 7 unified palette scopes.
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Sessions,
        Self::Commands,
        Self::Archived,
        Self::QuickOpen,
        Self::Providers,
        Self::Billing,
    ];

    /// Category key registered inside [`CommandRegistry`] for this scope (`None` for `All`).
    pub const fn category_key(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Sessions => Some("sessions"),
            Self::Commands => Some("commands"),
            Self::Archived => Some("archived"),
            Self::QuickOpen => Some("quick_open"),
            Self::Providers => Some("providers"),
            Self::Billing => Some("billing"),
        }
    }

    /// Bilingual user-facing scope pill label.
    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::All => tr_str(lang, "全部", "All"),
            Self::Sessions => tr_str(lang, "会话", "Sessions"),
            Self::Commands => tr_str(lang, "命令", "Commands"),
            Self::Archived => tr_str(lang, "已归档", "Archived"),
            Self::QuickOpen => tr_str(lang, "快速打开", "Quick Open"),
            Self::Providers => tr_str(lang, "服务商", "Providers"),
            Self::Billing => tr_str(lang, "账单与用量", "Billing"),
        }
    }

    /// Maps a legacy [`GlobalSearchTab`] onto the single unified [`PaletteScope`].
    pub const fn from_global_search_tab(tab: GlobalSearchTab) -> Self {
        match tab {
            GlobalSearchTab::All => Self::All,
            GlobalSearchTab::Agents | GlobalSearchTab::Channels | GlobalSearchTab::Messages => {
                Self::Sessions
            }
            GlobalSearchTab::Files => Self::QuickOpen,
            GlobalSearchTab::Routines => Self::Commands,
        }
    }

    /// Projects this unified [`PaletteScope`] back to the closest [`GlobalSearchTab`].
    pub const fn to_global_search_tab(self) -> GlobalSearchTab {
        match self {
            Self::All => GlobalSearchTab::All,
            Self::Sessions | Self::Archived => GlobalSearchTab::Agents,
            Self::QuickOpen => GlobalSearchTab::Files,
            Self::Commands | Self::Providers | Self::Billing => GlobalSearchTab::All,
        }
    }

    /// Cycles to the next scope tab cleanly.
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Sessions,
            Self::Sessions => Self::Commands,
            Self::Commands => Self::Archived,
            Self::Archived => Self::QuickOpen,
            Self::QuickOpen => Self::Providers,
            Self::Providers => Self::Billing,
            Self::Billing => Self::All,
        }
    }

    /// Cycles to the previous scope tab cleanly.
    pub const fn prev(self) -> Self {
        match self {
            Self::All => Self::Billing,
            Self::Sessions => Self::All,
            Self::Commands => Self::Sessions,
            Self::Archived => Self::Commands,
            Self::QuickOpen => Self::Archived,
            Self::Providers => Self::QuickOpen,
            Self::Billing => Self::Providers,
        }
    }
}

/// Numbered (`1..=9`) workspace tab entry rendered during the 400ms `Mod`-hold overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabHintItem {
    pub slot: u8,
    pub label: String,
    pub target_id: String,
}

/// Pure state machine driving the 400ms `Mod`-hold `1..=9` tab hint overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModHoldTabHintState {
    pub threshold_ms: u64,
    pub hold_started_ms: Option<u64>,
    pub tab_hints_visible: bool,
    pub tab_hints: Vec<TabHintItem>,
}

impl Default for ModHoldTabHintState {
    fn default() -> Self {
        Self::new()
    }
}

impl ModHoldTabHintState {
    /// Initializes the `Mod`-hold tab hint tracker with the 400ms threshold and default `1..=9` slots.
    pub fn new() -> Self {
        let default_labels = [
            ("chats", "Chats"),
            ("work", "Workspace"),
            ("files", "Files"),
            ("review", "Review"),
            ("browser", "Browser"),
            ("tasks", "Tasks"),
            ("providers", "Providers"),
            ("billing", "Billing"),
            ("settings", "Settings"),
        ];
        let tab_hints = (1u8..=9)
            .zip(default_labels)
            .map(|(slot, (id, label))| TabHintItem {
                slot,
                label: label.to_string(),
                target_id: id.to_string(),
            })
            .collect();
        Self {
            threshold_ms: MOD_HOLD_TAB_HINT_DELAY_MS,
            hold_started_ms: None,
            tab_hints_visible: false,
            tab_hints,
        }
    }

    /// Replaces the displayed `1..=9` tab hint labels cleanly (clamped to 9 slots).
    pub fn set_tab_hints(&mut self, items: Vec<(String, String)>) {
        self.tab_hints = (1u8..=9)
            .zip(items)
            .map(|(slot, (target_id, label))| TabHintItem {
                slot,
                label,
                target_id,
            })
            .collect();
    }

    /// Begins tracking a `Mod` key hold at `now_ms`; hints remain hidden until 400ms elapses.
    pub fn on_mod_pressed(&mut self, now_ms: u64) {
        if self.hold_started_ms.is_none() {
            self.hold_started_ms = Some(now_ms);
        }
    }

    /// Advances the hold clock; reveals `tab_hints_visible` once held for `>= 400ms`.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        if let Some(started) = self.hold_started_ms {
            if now_ms.saturating_sub(started) >= self.threshold_ms {
                let changed = !self.tab_hints_visible;
                self.tab_hints_visible = true;
                return changed;
            }
        }
        false
    }

    /// Cancels `Mod`-hold tracking immediately on key release (including release before 400ms).
    pub fn cancel_tab_hints(&mut self) -> bool {
        let was_active = self.hold_started_ms.is_some() || self.tab_hints_visible;
        self.hold_started_ms = None;
        self.tab_hints_visible = false;
        was_active
    }

    /// Alias invoked when `ModifiersChangedEvent` indicates the primary modifier was released.
    pub fn mod_released(&mut self) -> bool {
        self.cancel_tab_hints()
    }

    /// Hides the tab hints overlay without retaining any stale hold timer.
    pub fn hide_tab_hints(&mut self) -> bool {
        self.cancel_tab_hints()
    }

    /// Selects a `1..=9` tab slot when a digit is pressed during `Mod`-hold and hides the overlay.
    pub fn select_tab_hint(&mut self, digit: u8) -> Option<TabHintItem> {
        if !(1..=9).contains(&digit) {
            return None;
        }
        let item = self.tab_hints.iter().find(|h| h.slot == digit).cloned();
        self.cancel_tab_hints();
        item
    }
}

/// Action emitted when the user activates an entry or closes [`UnifiedCommandPalette`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandPaletteAction {
    ExecuteCommand {
        id: String,
        slash_alias: Option<String>,
    },
    OpenSession {
        session_id: String,
        archived: bool,
    },
    QuickOpenFile {
        path: String,
    },
    OpenProviderConnect {
        provider_id: Option<String>,
    },
    OpenBilling {
        target: String,
    },
    OpenUsageDialog,
    OpenSettings {
        query: Option<String>,
    },
    ToggleAutoAccept,
    PointAndChat,
    Close,
}

/// Builds the canonical deterministic [`CompiledOverlayStack`] via [`OverlayStack`] Kahn toposort.
pub fn build_default_overlay_stack() -> CompiledOverlayStack {
    let mut stack = OverlayStack::new();
    let specs = [
        OverlaySpec::new(
            "surface_popover",
            VisualLayer::SurfacePopover,
            KeyBand::Low,
            EscapeBand::PagePopover,
        ),
        OverlaySpec::new(
            "inline_menu",
            VisualLayer::InlineMenu,
            KeyBand::Mid,
            EscapeBand::PagePopover,
        )
        .after(["surface_popover"]),
        OverlaySpec::new(
            "side_drawer",
            VisualLayer::SideDrawer,
            KeyBand::Mid,
            EscapeBand::Fallback,
        )
        .after(["inline_menu"]),
        OverlaySpec::new(
            "modal",
            VisualLayer::Modal,
            KeyBand::Modal,
            EscapeBand::SessionAction,
        )
        .after(["side_drawer"]),
        OverlaySpec::new(
            "command_palette",
            VisualLayer::CommandPalette,
            KeyBand::Popup,
            EscapeBand::Chrome,
        )
        .after(["modal"]),
        OverlaySpec::new(
            "permission_dock",
            VisualLayer::AuthModal,
            KeyBand::Popup,
            EscapeBand::SessionAction,
        )
        .after(["command_palette"]),
        OverlaySpec::new(
            "system_alert",
            VisualLayer::SystemAlert,
            KeyBand::Popup,
            EscapeBand::Chrome,
        )
        .after(["permission_dock"]),
        OverlaySpec::new(
            "toast",
            VisualLayer::Toast,
            KeyBand::Low,
            EscapeBand::Fallback,
        )
        .after(["system_alert"]),
    ];
    for spec in specs {
        let _ = stack.register(spec);
    }
    stack
        .build()
        .unwrap_or_else(|_| OverlayStack::new().build().expect("empty overlay stack"))
}

/// Pure, testable state controller for the unified Fabushi `⌘K` / `⌘P` Command Palette.
#[derive(Debug, Clone)]
pub struct CommandPaletteState {
    pub is_open: bool,
    pub dialog_size: DialogSize,
    pub scope: PaletteScope,
    pub query: String,
    pub selected_index: usize,
    pub registry: CommandRegistry,
    pub results: Vec<CommandMatch>,
    pub global_items_by_id: BTreeMap<String, GlobalSearchResultItem>,
    pub tab_hint_state: ModHoldTabHintState,
    pub host_os: HostOs,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self::new(HostOs::current())
    }
}

impl CommandPaletteState {
    /// Creates a pre-populated unified Fabushi Command Palette backed by [`CommandRegistry`].
    pub fn new(host_os: HostOs) -> Self {
        let keymap = Keymap::for_os(host_os);
        let mut registry = CommandRegistry::new();
        let builtins: [(
            &str,
            &str,
            Option<&str>,
            &str,
            i32,
            Option<KeyBind>,
            &[&str],
        ); 12] = [
            (
                "cmd:new_session",
                "New Fabushi Session",
                Some("/new"),
                "commands",
                100,
                Some(KeyBind::NewSession),
                &["session", "chat", "new", "新建会话"],
            ),
            (
                "cmd:auto_accept",
                "Toggle Auto-Accept Routine Permissions",
                Some("/auto-accept"),
                "commands",
                200,
                Some(KeyBind::AutoAcceptToggle),
                &["permission", "auto", "accept", "approve", "自动批准"],
            ),
            (
                "cmd:cycle_agent_mode",
                "Cycle Agent Mode (Build / Plan / Explore)",
                Some("/mode"),
                "commands",
                300,
                Some(KeyBind::AgentCycle),
                &["build", "plan", "explore", "agent", "模式"],
            ),
            (
                "cmd:btw_side_question",
                "Ask Side Question (/btw)",
                Some("/btw"),
                "commands",
                400,
                None,
                &["btw", "question", "side", "侧问"],
            ),
            (
                "cmd:goal_loop",
                "Start Autonomous Goal Loop (/goal)",
                Some("/goal"),
                "commands",
                500,
                None,
                &["goal", "autonomous", "loop", "目标"],
            ),
            (
                "cmd:settings",
                "Open Fabushi Settings",
                Some("/settings"),
                "commands",
                600,
                Some(KeyBind::Settings),
                &["preferences", "theme", "shortcuts", "设置"],
            ),
            (
                "provider:connect",
                "Connect AI Provider or Link Subscription",
                Some("/connect"),
                "providers",
                1000,
                Some(KeyBind::ConnectProvider),
                &[
                    "provider",
                    "fabushi",
                    "claude",
                    "chatgpt",
                    "copilot",
                    "oauth",
                    "服务商",
                ],
            ),
            (
                "provider:fabushi_cloud",
                "Fabushi Cloud / Go Subscription",
                None,
                "providers",
                1100,
                None,
                &["fabushi", "cloud", "go", "subscription", "发布士"],
            ),
            (
                "billing:summary",
                "Fabushi Subscription & Billing Center",
                Some("/billing"),
                "billing",
                2000,
                None,
                &[
                    "billing", "plan", "credits", "invoices", "topup", "账单", "订阅", "充值",
                ],
            ),
            (
                "billing:usage",
                "Usage & Quotas Monitor",
                Some("/usage"),
                "billing",
                2100,
                None,
                &["usage", "quota", "limits", "window", "用量", "配额"],
            ),
            (
                "billing:api_keys",
                "Manage Fabushi API Keys & Budgets",
                None,
                "billing",
                2200,
                None,
                &["api", "key", "budget", "fb_sk", "密钥", "预算"],
            ),
            (
                "session:archive_current",
                "Archive Current Session",
                Some("/archive"),
                "archived",
                3000,
                Some(KeyBind::ArchiveSession),
                &["archive", "archived", "归档"],
            ),
        ];
        for (id, title, slash, cat, order, bind, kws) in builtins {
            registry.register(CommandEntry {
                id: id.to_string(),
                title: title.to_string(),
                slash_alias: slash.map(str::to_string),
                category: cat.to_string(),
                order,
                shortcut_hint: bind.map(|b| keymap.format_binding(b)),
                keywords: kws.iter().map(|s| (*s).to_string()).collect(),
            });
        }
        let pac_os = match host_os {
            HostOs::MacOs => "macos",
            HostOs::Windows => "windows",
            HostOs::Linux => "linux",
        };
        let pac_hint = fabushi_ui_specs::point_and_chat::HotkeySpec::default_for_platform(pac_os)
            .display_label(matches!(host_os, HostOs::MacOs));
        registry.register(Self::build_point_and_chat_entry(pac_hint));

        let mut state = Self {
            is_open: false,
            dialog_size: DialogSize::Large,
            scope: PaletteScope::All,
            query: String::new(),
            selected_index: 0,
            registry,
            results: Vec::new(),
            global_items_by_id: BTreeMap::new(),
            tab_hint_state: ModHoldTabHintState::new(),
            host_os,
        };
        state.rebuild_results();
        state
    }

    fn build_point_and_chat_entry(shortcut_hint: String) -> CommandEntry {
        CommandEntry {
            id: "cmd:point_and_chat".to_string(),
            title: "Point and Chat · 指向提问".to_string(),
            slash_alias: Some("/point".to_string()),
            category: "commands".to_string(),
            order: 150,
            shortcut_hint: Some(shortcut_hint),
            keywords: vec![
                "point".into(),
                "chat".into(),
                "screen".into(),
                "ask".into(),
                "capture".into(),
                "select".into(),
                "指向提问".into(),
                "屏幕提问".into(),
                "截屏".into(),
            ],
        }
    }

    /// Updates the displayed shortcut badge for the `Point and Chat` palette command.
    pub fn set_point_and_chat_shortcut_hint(&mut self, hint: impl Into<String>) {
        self.registry
            .register(Self::build_point_and_chat_entry(hint.into()));
        self.rebuild_results();
    }

    /// Returns closed [`DialogSize`] bounds `(width, height)` in pixels (`680x600` for `Large`).
    pub const fn modal_dimensions(&self) -> (u32, u32) {
        match self.dialog_size.dimensions() {
            Some(dims) => dims,
            None => (680, 600),
        }
    }

    /// Registers dynamic active sessions into the `Sessions` scope.
    pub fn sync_sessions(&mut self, sessions: &[(String, String)]) {
        for (idx, (id, title)) in sessions.iter().enumerate() {
            self.registry.register(CommandEntry {
                id: format!("session:{id}"),
                title: title.clone(),
                slash_alias: None,
                category: "sessions".to_string(),
                order: 4000 + (idx as i32) * 10,
                shortcut_hint: None,
                keywords: vec!["session".into(), id.clone(), title.to_lowercase()],
            });
        }
        self.rebuild_results();
    }

    /// Registers archived sessions into the `Archived` scope.
    pub fn sync_archived_sessions(&mut self, sessions: &[(String, String)]) {
        for (idx, (id, title)) in sessions.iter().enumerate() {
            self.registry.register(CommandEntry {
                id: format!("archived:{id}"),
                title: title.clone(),
                slash_alias: None,
                category: "archived".to_string(),
                order: 5000 + (idx as i32) * 10,
                shortcut_hint: None,
                keywords: vec!["archived".into(), id.clone(), title.to_lowercase()],
            });
        }
        self.rebuild_results();
    }

    /// Registers workspace file paths into the `QuickOpen` (`⌘P`) scope.
    pub fn sync_quick_open_files(&mut self, files: &[String]) {
        for (idx, path) in files.iter().enumerate() {
            let basename = path.rsplit('/').next().unwrap_or(path).to_string();
            self.registry.register(CommandEntry {
                id: format!("file:{path}"),
                title: path.clone(),
                slash_alias: None,
                category: "quick_open".to_string(),
                order: 6000 + (idx as i32) * 10,
                shortcut_hint: None,
                keywords: vec!["file".into(), "open".into(), basename],
            });
        }
        self.rebuild_results();
    }

    /// Feeds live chats, agents, channels, messages, files, routines, and settings from
    /// [`GlobalSearchResultItem`] into the single unified [`CommandRegistry`] (`All`/`Sessions`/
    /// `QuickOpen`/`Commands`), removing any stale previously synced items while retaining built-ins.
    pub fn sync_global_search_items(&mut self, items: &[GlobalSearchResultItem]) {
        let stale_keys: Vec<String> = self.global_items_by_id.keys().cloned().collect();
        for key in stale_keys {
            self.registry.unregister(&key);
        }
        self.global_items_by_id.clear();

        for (idx, item) in items.iter().enumerate() {
            let category = match item.section {
                GlobalSearchSectionKind::Agents
                | GlobalSearchSectionKind::Channels
                | GlobalSearchSectionKind::Messages => "sessions",
                GlobalSearchSectionKind::Files => "quick_open",
                GlobalSearchSectionKind::Routines
                | GlobalSearchSectionKind::Actions
                | GlobalSearchSectionKind::Settings => "commands",
            };
            let entry_id = format!("gs:{}", item.id);
            let mut keywords = vec![
                item.section.singular_kind().to_string(),
                item.id.to_lowercase(),
                item.title.to_lowercase(),
            ];
            if !item.subtitle.trim().is_empty() {
                keywords.push(item.subtitle.to_lowercase());
            }
            if let Some(ref badge) = item.badge {
                if !badge.trim().is_empty() {
                    keywords.push(badge.to_lowercase());
                }
            }
            self.registry.register(CommandEntry {
                id: entry_id.clone(),
                title: item.title.clone(),
                slash_alias: None,
                category: category.to_string(),
                order: 3500 + (idx as i32) * 10,
                shortcut_hint: item.shortcut_hint.clone(),
                keywords,
            });
            self.global_items_by_id.insert(entry_id, item.clone());
        }
        self.rebuild_results();
    }

    /// Synchronizes scope, query, and live items from a [`GlobalSearchState`] snapshot into this
    /// canonical unified palette so chats/messages appear seamlessly in `All` & `Sessions`.
    pub fn sync_from_global_search_state(&mut self, gs: &GlobalSearchState) {
        self.scope = PaletteScope::from_global_search_tab(gs.active_tab);
        self.query = gs.query.clone();
        self.selected_index = 0;
        self.sync_global_search_items(&gs.results);
    }

    /// Opens the palette on the specified scope only if no blocking modal is active.
    pub fn try_open_for_scope(&mut self, scope: PaletteScope, modal_blocked: bool) -> bool {
        if modal_blocked {
            self.close();
            return false;
        }
        self.open(scope);
        true
    }

    /// Resolves any unified palette entry back into a [`GlobalSearchResultItem`] for root
    /// `AppShell` navigation (preserving original synced chat/message/file payloads losslessly).
    pub fn resolve_global_search_item_for_entry(
        &self,
        entry: &CommandEntry,
    ) -> GlobalSearchResultItem {
        if let Some(orig) = self.global_items_by_id.get(&entry.id) {
            return orig.clone();
        }
        if let Some(sid) = entry.id.strip_prefix("session:") {
            if sid != "archive_current" {
                return GlobalSearchResultItem {
                    id: format!("chat:{sid}:0"),
                    section: GlobalSearchSectionKind::Agents,
                    title: entry.title.clone(),
                    subtitle: "Session".to_string(),
                    badge: None,
                    avatar_seed: Some(sid.to_string()),
                    shortcut_hint: entry.shortcut_hint.clone(),
                };
            }
        }
        let (mapped_id, section) = match entry.id.as_str() {
            "cmd:new_session" => (
                "action:new_agent".to_string(),
                GlobalSearchSectionKind::Actions,
            ),
            "cmd:point_and_chat" => (
                "action:point_and_chat".to_string(),
                GlobalSearchSectionKind::Actions,
            ),
            "cmd:settings" => (
                "setting:main".to_string(),
                GlobalSearchSectionKind::Settings,
            ),
            "provider:connect" | "provider:fabushi_cloud" => (
                "setting:ai_providers".to_string(),
                GlobalSearchSectionKind::Settings,
            ),
            id if id.starts_with("billing:") => (
                "setting:main".to_string(),
                GlobalSearchSectionKind::Settings,
            ),
            other => (other.to_string(), GlobalSearchSectionKind::Actions),
        };
        GlobalSearchResultItem {
            id: mapped_id,
            section,
            title: entry.title.clone(),
            subtitle: entry
                .slash_alias
                .clone()
                .unwrap_or_else(|| entry.category.clone()),
            badge: None,
            avatar_seed: None,
            shortcut_hint: entry.shortcut_hint.clone(),
        }
    }

    /// Returns the 1-indexed match for `Cmd/Ctrl+1..9` direct jump inside the unified palette.
    pub fn result_at_shortcut_digit(&self, digit_1_to_9: usize) -> Option<&CommandMatch> {
        if !(1..=9).contains(&digit_1_to_9) {
            return None;
        }
        self.results.get(digit_1_to_9 - 1)
    }

    /// Opens the palette on the specified scope and refreshes results.
    pub fn open(&mut self, scope: PaletteScope) {
        self.is_open = true;
        self.scope = scope;
        self.query.clear();
        self.selected_index = 0;
        self.rebuild_results();
    }

    /// Closes the palette cleanly.
    pub fn close(&mut self) {
        self.is_open = false;
        self.query.clear();
        self.selected_index = 0;
    }

    /// Switches active scope tab and re-ranks matches.
    pub fn set_scope(&mut self, scope: PaletteScope) {
        self.scope = scope;
        self.selected_index = 0;
        self.rebuild_results();
    }

    /// Updates query string safely (pure subsequence matching via [`CommandRegistry`] / [`fuzzy_score`];
    /// special regex metacharacters like `[`, `(`, `*`, `+`, `?`, `$`, `\` never panic).
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.selected_index = 0;
        self.rebuild_results();
    }

    /// Rebuilds fuzzy-ranked matches for `(self.query, self.scope)`.
    pub fn rebuild_results(&mut self) {
        let trimmed = self.query.trim();
        let category = self.scope.category_key();
        let mut hits = self.registry.search(trimmed, category);

        // Ensure secondary substring fallback for queries with symbols/punctuation
        // without compiling any regex.
        if hits.is_empty() && !trimmed.is_empty() {
            let needle = trimmed.to_lowercase();
            let mut fallback: Vec<CommandMatch> = self
                .registry
                .list()
                .into_iter()
                .filter(|entry| {
                    category.is_none_or(|c| entry.category.eq_ignore_ascii_case(c))
                        && (entry.title.to_lowercase().contains(&needle)
                            || entry.id.to_lowercase().contains(&needle)
                            || entry
                                .keywords
                                .iter()
                                .any(|k| k.to_lowercase().contains(&needle)))
                })
                .map(|entry| {
                    let (score, matched_indices) =
                        fuzzy_score(&needle, &entry.title).unwrap_or((10, Vec::new()));
                    CommandMatch {
                        entry: entry.clone(),
                        score,
                        matched_indices,
                    }
                })
                .collect();
            fallback.sort_by(|a, b| b.score.cmp(&a.score));
            hits = fallback;
        }

        self.results = hits;
        if self.results.is_empty() {
            self.selected_index = 0;
        } else if self.selected_index >= self.results.len() {
            self.selected_index = self.results.len() - 1;
        }
    }

    pub fn select_next(&mut self) {
        if !self.results.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.results.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.results.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.results.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }

    pub fn selected_match(&self) -> Option<&CommandMatch> {
        self.results.get(self.selected_index)
    }

    /// Converts the currently highlighted result into a typed [`CommandPaletteAction`].
    pub fn activate_selected(&mut self) -> Option<CommandPaletteAction> {
        let entry = self.selected_match()?.entry.clone();
        self.close();
        Some(Self::action_for_entry(&entry))
    }

    /// Maps a [`CommandEntry`] to its typed [`CommandPaletteAction`].
    pub fn action_for_entry(entry: &CommandEntry) -> CommandPaletteAction {
        if let Some(raw_gs) = entry.id.strip_prefix("gs:") {
            if let Some(rest) = raw_gs.strip_prefix("chat:") {
                let sid = rest.split(':').next().unwrap_or(rest);
                return CommandPaletteAction::OpenSession {
                    session_id: sid.to_string(),
                    archived: false,
                };
            }
            if let Some(rest) = raw_gs.strip_prefix("msg:") {
                let sid = rest.split(':').next().unwrap_or(rest);
                return CommandPaletteAction::OpenSession {
                    session_id: sid.to_string(),
                    archived: false,
                };
            }
            if let Some(path) = raw_gs.strip_prefix("file:") {
                return CommandPaletteAction::QuickOpenFile {
                    path: path.to_string(),
                };
            }
            if raw_gs == "setting:ai_providers" {
                return CommandPaletteAction::OpenProviderConnect { provider_id: None };
            }
            if let Some(sec) = raw_gs.strip_prefix("setting:") {
                return CommandPaletteAction::OpenSettings {
                    query: Some(sec.to_string()),
                };
            }
            if raw_gs == "action:point_and_chat" {
                return CommandPaletteAction::PointAndChat;
            }
            return CommandPaletteAction::ExecuteCommand {
                id: raw_gs.to_string(),
                slash_alias: entry.slash_alias.clone(),
            };
        }
        if let Some(sid) = entry.id.strip_prefix("session:") {
            if sid != "archive_current" {
                return CommandPaletteAction::OpenSession {
                    session_id: sid.to_string(),
                    archived: false,
                };
            }
        }
        if let Some(sid) = entry.id.strip_prefix("archived:") {
            return CommandPaletteAction::OpenSession {
                session_id: sid.to_string(),
                archived: true,
            };
        }
        if let Some(path) = entry.id.strip_prefix("file:") {
            return CommandPaletteAction::QuickOpenFile {
                path: path.to_string(),
            };
        }
        match entry.id.as_str() {
            "cmd:point_and_chat" => CommandPaletteAction::PointAndChat,
            "cmd:auto_accept" => CommandPaletteAction::ToggleAutoAccept,
            "cmd:settings" => CommandPaletteAction::OpenSettings { query: None },
            "provider:connect" => CommandPaletteAction::OpenProviderConnect { provider_id: None },
            "provider:fabushi_cloud" => CommandPaletteAction::OpenProviderConnect {
                provider_id: Some("fabushi".to_string()),
            },
            "billing:usage" => CommandPaletteAction::OpenUsageDialog,
            id if id.starts_with("billing:") => CommandPaletteAction::OpenBilling {
                target: id.trim_start_matches("billing:").to_string(),
            },
            _ => CommandPaletteAction::ExecuteCommand {
                id: entry.id.clone(),
                slash_alias: entry.slash_alias.clone(),
            },
        }
    }

    /// Handles keyboard navigation & typing inside the unified palette.
    pub fn handle_key_input(&mut self, key: &str, shift: bool) -> Option<CommandPaletteAction> {
        match key {
            "escape" => {
                self.close();
                Some(CommandPaletteAction::Close)
            }
            "down" => {
                self.select_next();
                None
            }
            "up" => {
                self.select_prev();
                None
            }
            "tab" => {
                self.set_scope(if shift {
                    self.scope.prev()
                } else {
                    self.scope.next()
                });
                None
            }
            "enter" => self.activate_selected(),
            "backspace" => {
                self.query.pop();
                self.selected_index = 0;
                self.rebuild_results();
                None
            }
            other if other.chars().count() == 1 => {
                self.query.push_str(other);
                self.selected_index = 0;
                self.rebuild_results();
                None
            }
            _ => None,
        }
    }
}

/// Renders the floating `1..=9` tab hint bar when `Mod` has been held for `>= 400ms`.
pub fn render_tab_hints_overlay(
    state: &ModHoldTabHintState,
    pal: &TdesktopThemePalette,
    lang: &str,
) -> Option<AnyElement> {
    if !state.tab_hints_visible || state.tab_hints.is_empty() {
        return None;
    }
    let ob = pal.openbot_palette();
    Some(
        div()
            .id("fabushi-mod-hold-tab-hints")
            .absolute()
            .bottom(px(20.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(12.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow(pal.popover_shadows())
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_muted())
                            .child(tr_str(lang, "快捷跳转", "Jump")),
                    )
                    .children(state.tab_hints.iter().map(|hint| {
                        div()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(ob.text_primary())
                                    .child(hint.slot.to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(hint.label.clone()),
                            )
                    })),
            )
            .into_any_element(),
    )
}

/// GPUI entity rendering the unified Fabushi `⌘K` / `⌘P` Command Palette (`DialogSize::Large`).
pub struct UnifiedCommandPalette {
    pub state: CommandPaletteState,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub focus_handle: FocusHandle,
}

impl EventEmitter<CommandPaletteAction> for UnifiedCommandPalette {}

impl Focusable for UnifiedCommandPalette {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl UnifiedCommandPalette {
    pub fn new(
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: CommandPaletteState::default(),
            palette,
            language_id: language_id.into(),
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn open_scope(&mut self, scope: PaletteScope, cx: &mut Context<Self>) {
        self.state.open(scope);
        cx.notify();
    }

    pub fn handle_palette_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        if let Some(action) = self.state.handle_key_input(key, shift) {
            cx.emit(action);
            cx.notify();
            return true;
        }
        cx.notify();
        true
    }
}

impl Render for UnifiedCommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.state.is_open {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let (modal_w, modal_h) = self.state.modal_dimensions();
        let active_scope = self.state.scope;
        let selected_idx = self.state.selected_index;
        let hover_row = ob.hover();
        let query_empty = self.state.query.is_empty();

        div()
            .id("fabushi-unified-command-palette-backdrop")
            .track_focus(&self.focus_handle)
            .absolute()
            .inset_0()
            .bg(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.45 })
            .flex()
            .items_start()
            .justify_center()
            .pt(px(64.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.state.close();
                    cx.emit(CommandPaletteAction::Close);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let key_lower = key.to_ascii_lowercase();
                let mods = event.keystroke.modifiers;
                let cmd = mods.platform || mods.control;

                if cmd && !mods.alt {
                    if matches!(
                        key_lower.as_str(),
                        "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
                    ) {
                        let clip_text = if key_lower == "v" {
                            cx.read_from_clipboard().and_then(|c| c.text())
                        } else {
                            None
                        };
                        let mut buf = this.state.query.clone();
                        let out = crate::components::ui::unified_input_edit(
                            cx,
                            crate::components::ui::ImeAnchorKey::CommandPalette,
                            &mut buf,
                            |st, text| {
                                st.apply_shortcut(
                                    text,
                                    &key_lower,
                                    mods.shift,
                                    false,
                                    false,
                                    clip_text.as_deref(),
                                )
                            },
                        );
                        if out.handled {
                            if let Some(clip) = out.write_clipboard {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(clip));
                            }
                            if out.mutated {
                                this.state.set_query(buf);
                            }
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                if !cmd
                    && matches!(
                        key_lower.as_str(),
                        "backspace" | "delete" | "left" | "right" | "home" | "end" | "space"
                    )
                {
                    let mut buf = this.state.query.clone();
                    let out = crate::components::ui::unified_input_edit(
                        cx,
                        crate::components::ui::ImeAnchorKey::CommandPalette,
                        &mut buf,
                        |st, text| {
                            st.apply_non_char_key(
                                text,
                                &key_lower,
                                mods.shift,
                                mods.alt,
                                false,
                            )
                        },
                    );
                    if out.handled {
                        if out.mutated {
                            this.state.set_query(buf);
                        }
                        crate::components::ui::notify_caret_activity();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
                if let Some(ch) = event.keystroke.key_char.as_deref() {
                    if !cmd
                        && !mods.alt
                        && !ch.is_empty()
                        && !ch.chars().all(|c| c.is_control())
                        && !matches!(key_lower.as_str(), "escape" | "enter" | "return" | "tab" | "backspace" | "up" | "down")
                    {
                        let clean = crate::components::ui::sanitize_paste_text(ch, false);
                        if !clean.is_empty() {
                            let mut buf = this.state.query.clone();
                            let mutated = crate::components::ui::unified_input_edit(
                                cx,
                                crate::components::ui::ImeAnchorKey::CommandPalette,
                                &mut buf,
                                |st, text| st.insert_text(text, &clean),
                            );
                            if mutated {
                                this.state.set_query(buf);
                            }
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                this.handle_palette_key(key, mods.shift, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("fabushi-unified-command-palette-card")
                    .w(px(modal_w as f32))
                    .max_h(px(modal_h as f32))
                    .rounded(px(14.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow(pal.popover_shadows())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .w_full()
                            .px(px(14.0))
                            .py(px(11.0))
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(tg_icon_rgba(IconName::Search, 15.0, ob.text_muted()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .cursor_text()
                                    .child(crate::components::ui::render_unified_single_line_input(
                                        &self.state.query,
                                        None,
                                        tr_str(
                                            &lang,
                                            "搜索发布士会话、命令、文件、服务商与账单...",
                                            "Search Fabushi sessions, commands, files, providers, billing...",
                                        ),
                                        true,
                                        false,
                                        false,
                                        14.0,
                                        crate::components::ui::ImeAnchorKey::CommandPalette,
                                        &self.palette,
                                    )),
                            )
                            .when(!query_empty, |el| {
                                el.child(
                                    div()
                                        .id("palette-clear-query")
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.state.set_query("");
                                                crate::components::ui::unified_input_force_reset(
                                                    cx,
                                                    crate::components::ui::ImeAnchorKey::CommandPalette,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon_rgba(IconName::Close, 13.0, ob.text_muted())),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(PaletteScope::ALL.into_iter().map(|scope| {
                                let is_active = scope == active_scope;
                                div()
                                    .id(("palette-scope", scope as usize))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded_full()
                                    .bg(if is_active {
                                        ob.surface_light()
                                    } else {
                                        ob.bg_control()
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_active {
                                        ob.text_on_light()
                                    } else {
                                        ob.text_secondary()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.state.set_scope(scope);
                                            cx.notify();
                                        }),
                                    )
                                    .child(scope.label(&lang))
                            })),
                    )
                    .child(if self.state.results.is_empty() {
                        div()
                            .id("palette-empty-state")
                            .w_full()
                            .py(px(32.0))
                            .px(px(16.0))
                            .flex()
                            .justify_center()
                            .text_size(px(13.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(&lang, "无匹配结果", "No results found"))
                            .into_any_element()
                    } else {
                        div()
                            .id("palette-results-list")
                            .w_full()
                            .flex_1()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(self.state.results.iter().take(12).enumerate().map(
                                |(idx, item)| {
                                    let is_sel = idx == selected_idx;
                                    let entry = item.entry.clone();
                                    div()
                                        .id(("palette-result", idx))
                                        .cursor_pointer()
                                        .w_full()
                                        .px(px(10.0))
                                        .py(px(8.0))
                                        .rounded(px(8.0))
                                        .when(is_sel, |el| el.bg(ob.bg_control_hover()))
                                        .hover(move |s| s.bg(hover_row))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.state.selected_index = idx;
                                                if let Some(action) = this.state.activate_selected() {
                                                    cx.emit(action);
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(13.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ob.text_primary())
                                                        .truncate()
                                                        .child(if entry.id == "cmd:point_and_chat" {
                                                            tr_str(
                                                                &lang,
                                                                "指向提问 · Point and Chat",
                                                                "Point and Chat · 指向提问",
                                                            )
                                                            .to_string()
                                                        } else {
                                                            entry.title.clone()
                                                        }),
                                                )
                                                .when_some(entry.slash_alias.clone(), |el, alias| {
                                                    el.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.5))
                                                            .rounded(px(5.0))
                                                            .bg(ob.bg_control())
                                                            .text_size(px(10.5))
                                                            .text_color(ob.text_muted())
                                                            .child(alias),
                                                    )
                                                }),
                                        )
                                        .when_some(entry.shortcut_hint.clone(), |el, hint| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(ob.bg_control())
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_secondary())
                                                    .child(hint),
                                            )
                                        })
                                },
                            ))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}

/// Builds a default dark theme palette for lightweight headless testing of the palette entity.
pub fn default_palette_theme() -> TdesktopThemePalette {
    TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x0A84FF, 14, 12)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutChord {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub meta: bool,
    pub code: String,
}

impl ShortcutChord {
    pub fn new(ctrl: bool, alt: bool, shift: bool, meta: bool, code: impl Into<String>) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            meta,
            code: code.into(),
        }
    }

    pub fn normalized_key(&self) -> (bool, bool, bool, bool, String) {
        (
            self.ctrl,
            self.alt,
            self.shift,
            self.meta,
            self.code.trim().to_ascii_lowercase(),
        )
    }

    pub fn matches(
        &self,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
        code: &str,
        is_composing: bool,
    ) -> bool {
        if is_composing {
            return false;
        }
        self.ctrl == ctrl
            && self.alt == alt
            && self.shift == shift
            && self.meta == meta
            && self.code.eq_ignore_ascii_case(code.trim())
    }
}

#[cfg(test)]
mod point_and_chat_palette_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn point_and_chat_command_is_searchable_bilingually_and_emits_action() {
        let mut mac_palette = CommandPaletteState::new(HostOs::MacOs);
        mac_palette.set_query("point");
        let first = mac_palette.selected_match().expect("match 'point'");
        assert_eq!(first.entry.id, "cmd:point_and_chat");
        assert_eq!(first.entry.shortcut_hint.as_deref(), Some("⌥Space"));
        assert_eq!(
            mac_palette.activate_selected(),
            Some(CommandPaletteAction::PointAndChat)
        );

        let mut linux_palette = CommandPaletteState::new(HostOs::Linux);
        linux_palette.set_query("指向提问");
        let zh_match = linux_palette.selected_match().expect("match zh label");
        assert_eq!(zh_match.entry.id, "cmd:point_and_chat");
        assert_eq!(
            zh_match.entry.shortcut_hint.as_deref(),
            Some("Alt+Shift+Space")
        );
        linux_palette.set_point_and_chat_shortcut_hint("Ctrl+Alt+Space");
        let updated = linux_palette.selected_match().expect("updated match");
        assert_eq!(
            updated.entry.shortcut_hint.as_deref(),
            Some("Ctrl+Alt+Space")
        );
        assert_eq!(
            linux_palette.activate_selected(),
            Some(CommandPaletteAction::PointAndChat)
        );
    }
}
