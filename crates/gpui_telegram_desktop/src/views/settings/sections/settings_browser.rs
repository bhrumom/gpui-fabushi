//! Settings > Browser section modeled after OpenCode's `plugins/browser/settings.luau`
//! and Fabushi's OpenBot grouped-card settings design (`settings_theme_ui.rs`).
//!
//! Provides:
//! 1. Built-in CEF 156 Browser Engine lifecycle card (status, download progress, failure stderr,
//!    disk size, Start/Restart, Repair & Reinstall, Uninstall, Open Browser, background prefetch).
//! 2. Browsing behavior (open links in Fabushi browser + Shift override hint, auto-open browser
//!    for AI agent pages, default search engine selector).
//! 3. Import from another browser (auto-discovered Chrome/Arc/Brave/Edge/Safari/Firefox/Zen/etc.
//!    profiles + Netscape `cookies.txt` / JSON cookie file import).
//! 4. Collapsible `Advanced` disclosure: share sign-ins with remote servers, saved site
//!    permissions (Allow/Block toggle + Remove), browser data counts + Clear History / Clear
//!    Browsing Data (with 2-step confirmation), and Engine Diagnostics + Copy Report.

use bot_browser::engine::{
    DetectedBrowserSource, EngineDiagnosticsSnapshot, EngineStatus, PermissionKind, SearchEngine,
    SiteDecision, SiteSetting, ENGINE_DOWNLOAD_MB, SOCKET_PATH_MAX,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::app::preferences::BrowserPreferences;
use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon_rgba, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::settings_theme_ui::{
    settings_action_row_desc, settings_card_bg, settings_container, settings_group_card,
    settings_info_row, settings_section_block, settings_static_row, settings_toggle_row,
    SETTINGS_CARD_RADIUS_PX,
};

/// Active text input field inside `Settings > Browser` subagent policy card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsBrowserInputField {
    #[default]
    None,
    SubagentModel,
    Allowlist,
    Blocklist,
}

/// Live browser snapshot pushed from `AppShell` into `SettingsBrowserSections`.
#[derive(Clone, Debug, Default)]
pub struct BrowserSettingsSnapshot {
    pub diagnostics: Option<EngineDiagnosticsSnapshot>,
    pub detected_browsers: Vec<DetectedBrowserSource>,
    pub site_permissions: Vec<SiteDecision>,
    pub cookie_count: Option<usize>,
    pub status_notice: Option<(bool, String)>,
    pub busy_label: Option<String>,
    /// Candidate lightweight / multimodal models discovered from configured providers.
    pub available_models: Vec<String>,
}

/// Typed user actions emitted by `SettingsBrowserSections` up through `SettingsRouter` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsBrowserEvent {
    UpdatePrefs(BrowserPreferences),
    DownloadOrStartEngine,
    RestartEngine,
    ReinstallEngine,
    UninstallEngine,
    OpenBrowserWorkspace,
    RefreshState,
    ImportBrowserProfile {
        browser_id: String,
        browser_name: String,
        profile_id: String,
        profile_name: String,
    },
    ImportCookieFile,
    SetSitePermission {
        origin: String,
        permission: PermissionKind,
        setting: SiteSetting,
    },
    RemoveSitePermission {
        origin: String,
        permission: PermissionKind,
    },
    ClearHistoryOnly,
    ClearAllBrowsingData,
    CopyDiagnostics,
}

pub struct SettingsBrowserSections {
    pub prefs: BrowserPreferences,
    pub snapshot: BrowserSettingsSnapshot,
    pub advanced_expanded: bool,
    pub confirm_clear_all: bool,
    pub confirm_uninstall: bool,
    pub active_input: SettingsBrowserInputField,
    pub subagent_model_draft: String,
    pub allowlist_draft: String,
    pub blocklist_draft: String,
    pub allowlist_error: Option<String>,
    pub blocklist_error: Option<String>,
    pub ime_preedit: Option<String>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_event: Option<SettingsBrowserEvent>,
}

impl SettingsBrowserSections {
    pub fn new() -> Self {
        Self {
            prefs: BrowserPreferences::default(),
            snapshot: BrowserSettingsSnapshot::default(),
            advanced_expanded: false,
            confirm_clear_all: false,
            confirm_uninstall: false,
            active_input: SettingsBrowserInputField::None,
            subagent_model_draft: String::new(),
            allowlist_draft: String::new(),
            blocklist_draft: String::new(),
            allowlist_error: None,
            blocklist_error: None,
            ime_preedit: None,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            language_id: "zh-CN".to_string(),
            pending_event: None,
        }
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        let mut s = Self::new();
        s.palette = palette;
        s.language_id = language_id.to_string();
        s
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn sync_preferences(&mut self, prefs: &BrowserPreferences) {
        self.prefs = prefs.clone();
        if self.active_input != SettingsBrowserInputField::SubagentModel {
            self.subagent_model_draft = prefs.browser_subagent_model.clone().unwrap_or_default();
        }
    }

    pub fn sync_snapshot(&mut self, snapshot: BrowserSettingsSnapshot) {
        self.snapshot = snapshot;
    }

    pub fn set_notice(&mut self, is_error: bool, msg: impl Into<String>) {
        self.snapshot.status_notice = Some((is_error, msg.into()));
    }

    pub fn take_event(&mut self) -> Option<SettingsBrowserEvent> {
        self.pending_event.take()
    }

    fn emit_event(&mut self, ev: SettingsBrowserEvent) {
        self.pending_event = Some(ev);
    }

    fn emit_prefs_changed(&mut self) {
        self.pending_event = Some(SettingsBrowserEvent::UpdatePrefs(self.prefs.clone()));
    }

    pub fn focus_input(&mut self, field: SettingsBrowserInputField) {
        self.active_input = field;
        self.ime_preedit = None;
        if field == SettingsBrowserInputField::SubagentModel && self.subagent_model_draft.is_empty()
        {
            self.subagent_model_draft = self
                .prefs
                .browser_subagent_model
                .clone()
                .unwrap_or_default();
        }
    }

    pub fn active_input_text(&self) -> &str {
        match self.active_input {
            SettingsBrowserInputField::SubagentModel => self.subagent_model_draft.as_str(),
            SettingsBrowserInputField::Allowlist => self.allowlist_draft.as_str(),
            SettingsBrowserInputField::Blocklist => self.blocklist_draft.as_str(),
            SettingsBrowserInputField::None => "",
        }
    }

    pub fn push_input_text(&mut self, text: &str) -> bool {
        let clean = crate::components::ui::sanitize_paste_text(text, false);
        if clean.is_empty() {
            return false;
        }
        match self.active_input {
            SettingsBrowserInputField::SubagentModel => {
                self.subagent_model_draft.push_str(&clean);
                true
            }
            SettingsBrowserInputField::Allowlist => {
                self.allowlist_draft.push_str(&clean);
                self.allowlist_error = None;
                true
            }
            SettingsBrowserInputField::Blocklist => {
                self.blocklist_draft.push_str(&clean);
                self.blocklist_error = None;
                true
            }
            SettingsBrowserInputField::None => false,
        }
    }

    pub fn backspace_active_input(&mut self) -> bool {
        match self.active_input {
            SettingsBrowserInputField::SubagentModel => {
                crate::components::ui::pop_last_char(&mut self.subagent_model_draft)
            }
            SettingsBrowserInputField::Allowlist => {
                self.allowlist_error = None;
                crate::components::ui::pop_last_char(&mut self.allowlist_draft)
            }
            SettingsBrowserInputField::Blocklist => {
                self.blocklist_error = None;
                crate::components::ui::pop_last_char(&mut self.blocklist_draft)
            }
            SettingsBrowserInputField::None => false,
        }
    }

    pub fn clear_active_input(&mut self) -> bool {
        match self.active_input {
            SettingsBrowserInputField::SubagentModel => {
                self.subagent_model_draft.clear();
                true
            }
            SettingsBrowserInputField::Allowlist => {
                self.allowlist_draft.clear();
                self.allowlist_error = None;
                true
            }
            SettingsBrowserInputField::Blocklist => {
                self.blocklist_draft.clear();
                self.blocklist_error = None;
                true
            }
            SettingsBrowserInputField::None => false,
        }
    }

    pub fn handle_non_char_key(&mut self, key: &str) -> bool {
        if self.active_input == SettingsBrowserInputField::None {
            return false;
        }
        match key {
            "backspace" => {
                self.backspace_active_input();
                true
            }
            "escape" => {
                self.active_input = SettingsBrowserInputField::None;
                self.ime_preedit = None;
                true
            }
            "enter" => {
                match self.active_input {
                    SettingsBrowserInputField::SubagentModel => {
                        self.commit_subagent_model_draft();
                    }
                    SettingsBrowserInputField::Allowlist => {
                        let _ = self.submit_allowlist_draft();
                    }
                    SettingsBrowserInputField::Blocklist => {
                        let _ = self.submit_blocklist_draft();
                    }
                    SettingsBrowserInputField::None => return false,
                }
                true
            }
            _ => false,
        }
    }

    /// Selects a browser subagent model (`None` / blank restores inheriting the primary model).
    pub fn select_subagent_model(&mut self, model: Option<String>) {
        self.prefs.set_browser_subagent_model(model);
        self.subagent_model_draft = self
            .prefs
            .browser_subagent_model
            .clone()
            .unwrap_or_default();
        self.emit_prefs_changed();
    }

    /// Commits the current custom model input draft into preferences and emits `UpdatePrefs`.
    pub fn commit_subagent_model_draft(&mut self) {
        let draft = self.subagent_model_draft.trim().to_string();
        self.select_subagent_model((!draft.is_empty()).then_some(draft));
    }

    /// Toggles `agent_allow_loopback_dev` and emits `UpdatePrefs`.
    pub fn toggle_loopback_dev(&mut self) {
        self.prefs.agent_allow_loopback_dev = !self.prefs.agent_allow_loopback_dev;
        self.emit_prefs_changed();
    }

    /// Validates, normalizes, and adds `allowlist_draft` into `prefs.agent_allowed_origins`.
    pub fn submit_allowlist_draft(&mut self) -> Result<String, String> {
        let raw = self.allowlist_draft.trim().to_string();
        if raw.is_empty() {
            let msg = if self.language_id.starts_with("zh") {
                "请输入域名规则（例如 docs.rs、*.github.com 或 http://127.0.0.1:3000）".to_string()
            } else {
                "Enter a domain rule (e.g. docs.rs, *.github.com, or http://127.0.0.1:3000)"
                    .to_string()
            };
            self.allowlist_error = Some(msg.clone());
            return Err(msg);
        }
        match self.prefs.add_allowed_origin(&raw) {
            Ok(normalized) => {
                self.allowlist_draft.clear();
                self.allowlist_error = None;
                self.emit_prefs_changed();
                Ok(normalized)
            }
            Err(err) => {
                let msg = if self.language_id.starts_with("zh") {
                    format!("域名白名单规则格式无效：{err}")
                } else {
                    format!("Invalid allowlist rule: {err}")
                };
                self.allowlist_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Removes a rule from `prefs.agent_allowed_origins` and emits `UpdatePrefs` when changed.
    pub fn remove_allowlist_rule(&mut self, rule: &str) -> bool {
        if self.prefs.remove_allowed_origin(rule) {
            self.allowlist_error = None;
            self.emit_prefs_changed();
            true
        } else {
            false
        }
    }

    /// Validates, normalizes, and adds `blocklist_draft` into `prefs.agent_blocked_origins`.
    pub fn submit_blocklist_draft(&mut self) -> Result<String, String> {
        let raw = self.blocklist_draft.trim().to_string();
        if raw.is_empty() {
            let msg = if self.language_id.starts_with("zh") {
                "请输入需要永久禁止的域名规则（例如 ads.example.com 或 *.tracker.example）"
                    .to_string()
            } else {
                "Enter a domain rule to block (e.g. ads.example.com or *.tracker.example)"
                    .to_string()
            };
            self.blocklist_error = Some(msg.clone());
            return Err(msg);
        }
        match self.prefs.add_blocked_origin(&raw) {
            Ok(normalized) => {
                self.blocklist_draft.clear();
                self.blocklist_error = None;
                self.emit_prefs_changed();
                Ok(normalized)
            }
            Err(err) => {
                let msg = if self.language_id.starts_with("zh") {
                    format!("域名黑名单规则格式无效：{err}")
                } else {
                    format!("Invalid blocklist rule: {err}")
                };
                self.blocklist_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Removes a rule from `prefs.agent_blocked_origins` and emits `UpdatePrefs` when changed.
    pub fn remove_blocklist_rule(&mut self, rule: &str) -> bool {
        if self.prefs.remove_blocked_origin(rule) {
            self.blocklist_error = None;
            self.emit_prefs_changed();
            true
        } else {
            false
        }
    }
}

impl Default for SettingsBrowserSections {
    fn default() -> Self {
        Self::new()
    }
}

fn format_bytes_human(bytes: u64) -> String {
    if bytes == 0 {
        return "0 MB".to_string();
    }
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.2} GB", mb / 1000.0)
    } else if mb >= 10.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.1} MB", mb)
    }
}

fn pill_button<V: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    disabled: bool,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let (bg, hover_bg, fg, border) = if primary {
        (ob.accent(), ob.accent_hover(), rgb(0xffffff), ob.accent())
    } else if danger {
        (
            ob.bg_control(),
            ob.bg_control_hover(),
            ob.danger(),
            ob.border_strong_hairline(),
        )
    } else {
        (
            ob.bg_control(),
            ob.bg_control_hover(),
            ob.text_primary(),
            ob.border_strong_hairline(),
        )
    };
    let mut el = div()
        .id(id.into())
        .h(px(pal.scaled_px(28.0)))
        .px(px(pal.scaled_px(11.0)))
        .rounded(px(pal.scaled_px(7.0)))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(pal.scaled_px(12.0)))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into());

    if disabled {
        el = el.opacity(0.5);
    } else {
        el = el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.notify();
                cx.stop_propagation();
            }),
        );
    }
    el.into_any_element()
}

impl Render for SettingsBrowserSections {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = &self.language_id;
        div()
            .id("settings-browser-root")
            .flex_1()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "Fabushi 浏览器设置", "Fabushi Browser Settings")),
            )
    }
}
