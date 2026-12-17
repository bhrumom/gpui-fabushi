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

/// Sanitized shared Chrome tab displayed in `Settings > Browser > Fabushi Chrome Extension`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionSharedTabRow {
    pub namespaced_tab_id: String,
    pub title: String,
    pub sanitized_url: String,
    pub active: bool,
}

/// Pending cross-end extension approval (`approval-sync-v1`) displayed inline for Desktop action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingExtensionApprovalRow {
    pub approval_id: String,
    pub kind: String,
    pub origin: String,
    pub host: String,
    pub summary: String,
    pub args_hash: String,
    /// Only `true` for `kind == "site"`; sensitive kinds NEVER permit `"always"`.
    pub allows_always: bool,
}

/// Pending 3-choice Number-Matching Extension Sign-In request from
/// `GET /api/v1/fabushi/extension-sign-in/requests`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingExtensionSignInRow {
    pub id: String,
    pub choices: [u8; 3],
    pub platform: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

/// Live snapshot of Fabushi Desktop's local Chrome Extension loopback bridge, shared tabs,
/// synced allowed/blocked origins, cross-end approvals, and pending extension sign-in requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopExtensionSnapshot {
    pub running: bool,
    pub port: Option<u16>,
    pub ws_url: Option<String>,
    pub host_id: Option<String>,
    pub discovery_file_path: Option<String>,
    pub native_messaging_host_name: String,
    pub native_messaging_ready: bool,
    pub connected: bool,
    pub connected_extension_id: Option<String>,
    pub connected_extension_version: Option<String>,
    pub connected_sessions: usize,
    pub share_enabled: bool,
    pub shared_tabs: Vec<ExtensionSharedTabRow>,
    pub synced_allowed_origins: Vec<String>,
    pub synced_blocked_origins: Vec<String>,
    pub pending_approvals: Vec<PendingExtensionApprovalRow>,
    pub pending_sign_in_requests: Vec<PendingExtensionSignInRow>,
    pub sign_in_snoozed_until: Option<String>,
    pub last_error: Option<String>,
}

/// Live Chrome-style account browser sync status displayed in `Settings > Browser`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserSyncStatusSnapshot {
    pub authenticated: bool,
    pub account_label: Option<String>,
    pub vault_unlocked: bool,
    pub vault_locked_needs_action: bool,
    pub encryption_mode: Option<String>,
    pub can_upgrade_to_account_auto_sync: bool,
    pub syncing: bool,
    pub last_sync_label: Option<String>,
    pub last_sync_summary: Option<String>,
    pub last_error: Option<String>,
    pub cookies_count: usize,
    pub passwords_count: usize,
    pub history_count: usize,
    pub bookmarks_count: usize,
    pub open_tabs_count: usize,
    pub permissions_count: usize,
    pub fingerprint_profiles_count: usize,
    pub fingerprint_cookies_count: usize,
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
    /// Live Fabushi Chrome Extension loopback bridge, approvals, and sign-in requests.
    pub extension: DesktopExtensionSnapshot,
    /// Live Chrome-style account browser data synchronization status & counters.
    pub sync_status: BrowserSyncStatusSnapshot,
    /// Persistent Fabushi Fingerprint Browser profiles (strictly redacted — never raw passwords).
    pub fingerprint_profiles: Vec<crate::views::browser::FingerprintProfileUiItem>,
    /// Optional default fingerprint profile ID selected for new browser tabs/sessions.
    pub default_fingerprint_profile_id: Option<String>,
    /// Tracked website login sessions monitored by automatic session keep-alive.
    pub keepalive_sites: Vec<bot_browser::session_keepalive::KeepAliveSiteState>,
    /// Whether a background or manual session keep-alive pass is currently running.
    pub keepalive_busy: bool,
}

/// Typed user actions emitted by `SettingsBrowserSections` up through `SettingsRouter` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsBrowserEvent {
    UpdatePrefs(BrowserPreferences),
    SyncBrowserNow,
    EnableAccountAutoSync,
    OpenLoginForSync,
    OpenPrivacyVaultSettings,
    RefreshAllKeepAliveSessions,
    RefreshSingleKeepAliveSite {
        profile_id: String,
        site_domain: String,
    },
    ToggleKeepAliveSitePaused {
        profile_id: String,
        site_domain: String,
    },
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
    RotateExtensionBridgeSecret,
    EmergencyStopExtension,
    ResolveExtensionApproval {
        approval_id: String,
        decision: String,
    },
    AnswerExtensionSignIn {
        request_id: String,
        number: u8,
    },
    DenyExtensionSignIn {
        request_id: String,
        snooze: Option<String>,
    },
    ClearExtensionSignInSnooze,
    CopyExtensionNativeManifest,
    CreateFingerprintProfile {
        template_id: String,
        name: Option<String>,
    },
    SelectDefaultFingerprintProfile(Option<String>),
    AuditFingerprintProfile(String),
    DeleteFingerprintProfile(String),
    OpenFingerprintStudio {
        profile_id: Option<String>,
    },
    OpenFingerprintProfileNewTab(String),
    TestFingerprintProxy(String),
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

    pub(crate) fn emit_event(&mut self, ev: SettingsBrowserEvent) {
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

    fn render_chrome_extension_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let ext = &self.snapshot.extension;

        let (status_label, status_color) = if ext.connected {
            let ver = ext
                .connected_extension_version
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|v| format!(" · v{v}"))
                .unwrap_or_default();
            let txt = if is_zh {
                format!("本地直连{ver}")
            } else {
                format!("Local Direct{ver}")
            };
            (txt, ob.success())
        } else if ext.running {
            (
                tr_str(&lang, "离线（等待扩展连接）", "Offline (awaiting extension)").to_string(),
                ob.text_secondary(),
            )
        } else {
            (tr_str(&lang, "离线", "Offline").to_string(), ob.text_muted())
        };

        let port_label = ext
            .port
            .map(|p| format!("127.0.0.1:{p}"))
            .unwrap_or_else(|| tr_str(&lang, "未启动", "not started").to_string());
        let host_name = if ext.native_messaging_host_name.is_empty() {
            "com.fabushi.extension_host"
        } else {
            ext.native_messaging_host_name.as_str()
        };
        let nm_label = if ext.native_messaging_ready {
            tr_str(&lang, "Native Host 已就绪", "Native Host ready")
        } else {
            tr_str(&lang, "仅本地回环文件", "Loopback discovery file")
        };
        let tabs_count = ext.shared_tabs.len();
        let ext_subtitle = if is_zh {
            format!(
                "回环桥接 {port_label} · {nm_label} ({host_name}) · 共享 Chrome 标签页：{tabs_count}"
            )
        } else {
            format!(
                "Loopback {port_label} · {nm_label} ({host_name}) · Shared Chrome tabs: {tabs_count}"
            )
        };

        let mut rows: Vec<AnyElement> = Vec::new();

        // 1. Connection status + Rotate Secret / Emergency Stop / Native Manifest actions
        let header_row = div()
            .w_full()
            .px(px(pal.scaled_px(16.0)))
            .py(px(pal.scaled_px(14.0)))
            .flex()
            .flex_col()
            .gap(px(pal.scaled_px(10.0)))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(pal.scaled_px(10.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(pal.scaled_px(8.0)))
                                    .child(
                                        div()
                                            .text_size(px(pal.scaled_px(14.0)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(tr_str(
                                                &lang,
                                                "Fabushi Chrome 扩展桥接",
                                                "Fabushi Chrome Extension Bridge",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .px(px(pal.scaled_px(7.0)))
                                            .py(px(2.0))
                                            .rounded(px(pal.scaled_px(999.0)))
                                            .bg(ob.bg_control())
                                            .border_1()
                                            .border_color(ob.border_hairline())
                                            .text_size(px(pal.scaled_px(11.0)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(status_color)
                                            .child(status_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .text_color(ob.text_muted())
                                    .child(ext_subtitle),
                            )
                            .when_some(ext.connected_extension_id.clone(), |col, ext_id| {
                                col.child(
                                    div()
                                        .text_size(px(pal.scaled_px(11.5)))
                                        .text_color(ob.text_secondary())
                                        .child(if is_zh {
                                            format!(
                                                "已连接扩展 ID：{ext_id} · 会话数：{}",
                                                ext.connected_sessions
                                            )
                                        } else {
                                            format!(
                                                "Connected Extension ID: {ext_id} · Sessions: {}",
                                                ext.connected_sessions
                                            )
                                        }),
                                )
                            })
                            .when_some(ext.last_error.clone(), |col, err| {
                                col.child(
                                    div()
                                        .text_size(px(pal.scaled_px(11.5)))
                                        .text_color(ob.danger())
                                        .child(err),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(pal.scaled_px(8.0)))
                    .child(pill_button(
                        "settings-ext-rotate-secret",
                        tr_str(&lang, "轮换桥接密钥", "Rotate Bridge Secret"),
                        false,
                        false,
                        !ext.running,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::RotateExtensionBridgeSecret);
                        },
                        cx,
                    ))
                    .child(pill_button(
                        "settings-ext-emergency-stop",
                        tr_str(&lang, "紧急停止扩展", "Emergency Stop Extension"),
                        false,
                        true,
                        !ext.running && !ext.connected,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::EmergencyStopExtension);
                        },
                        cx,
                    ))
                    .child(pill_button(
                        "settings-ext-copy-manifest",
                        tr_str(&lang, "复制 Native Host 清单", "Copy Native Host Manifest"),
                        false,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::CopyExtensionNativeManifest);
                        },
                        cx,
                    )),
            )
            .into_any_element();
        rows.push(header_row);

        // 2. Inline Extension Sign-In 3-Choice Number-Matching Approval Cards
        for (idx, req) in ext.pending_sign_in_requests.iter().enumerate() {
            let platform_note = req
                .platform
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or("Chrome");
            let req_id_deny = req.id.clone();
            let req_id_snooze = req.id.clone();
            let choice_buttons: Vec<AnyElement> = req
                .choices
                .iter()
                .enumerate()
                .map(|(cidx, &num)| {
                    let req_id = req.id.clone();
                    pill_button(
                        SharedString::from(format!("settings-ext-signin-{idx}-choice-{cidx}")),
                        SharedString::from(format!("{num:02}")),
                        true,
                        false,
                        false,
                        pal,
                        move |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::AnswerExtensionSignIn {
                                request_id: req_id.clone(),
                                number: num,
                            });
                        },
                        cx,
                    )
                })
                .collect();

            let card = div()
                .w_full()
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(12.0)))
                .flex()
                .flex_col()
                .gap(px(pal.scaled_px(8.0)))
                .bg(ob.bg_control())
                .child(
                    div()
                        .text_size(px(pal.scaled_px(13.0)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            format!("Fabushi 扩展登录验证（{platform_note}）")
                        } else {
                            format!("Fabushi Extension Sign-In Verification ({platform_note})")
                        }),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_secondary())
                        .child(tr_str(
                            &lang,
                            "请点击与 Chrome 扩展侧边栏中显示一致的两位验证码（选错将立即锁定本次请求）：",
                            "Select the 2-digit number matching your Fabushi Chrome Extension (a wrong pick immediately blocks the request):",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(pal.scaled_px(8.0)))
                        .children(choice_buttons)
                        .child(pill_button(
                            SharedString::from(format!("settings-ext-signin-{idx}-deny")),
                            tr_str(&lang, "拒绝", "Deny"),
                            false,
                            true,
                            false,
                            pal,
                            move |this: &mut Self, _| {
                                this.emit_event(SettingsBrowserEvent::DenyExtensionSignIn {
                                    request_id: req_id_deny.clone(),
                                    snooze: None,
                                });
                            },
                            cx,
                        ))
                        .child(pill_button(
                            SharedString::from(format!("settings-ext-signin-{idx}-snooze")),
                            tr_str(&lang, "拒绝并静默 1 小时", "Deny & Snooze 1h"),
                            false,
                            true,
                            false,
                            pal,
                            move |this: &mut Self, _| {
                                this.emit_event(SettingsBrowserEvent::DenyExtensionSignIn {
                                    request_id: req_id_snooze.clone(),
                                    snooze: Some("1h".to_string()),
                                });
                            },
                            cx,
                        )),
                )
                .into_any_element();
            rows.push(card);
        }

        if let Some(ref snoozed_until) = ext.sign_in_snoozed_until {
            rows.push(
                div()
                    .w_full()
                    .px(px(pal.scaled_px(16.0)))
                    .py(px(pal.scaled_px(10.0)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(pal.scaled_px(8.0)))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.warning())
                            .child(if is_zh {
                                format!("扩展登录提示已静默至：{snoozed_until}")
                            } else {
                                format!("Extension sign-in prompts snoozed until: {snoozed_until}")
                            }),
                    )
                    .child(pill_button(
                        "settings-ext-clear-snooze",
                        tr_str(&lang, "解除静默", "Clear Snooze"),
                        false,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::ClearExtensionSignInSnooze);
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }

        // 3. Pending Cross-End Approvals (`approval-sync-v1`, sensitive kinds never offer "Always")
        for (idx, appr) in ext.pending_approvals.iter().enumerate() {
            let aid_once = appr.approval_id.clone();
            let aid_always = appr.approval_id.clone();
            let aid_deny = appr.approval_id.clone();
            let mut btns: Vec<AnyElement> = vec![pill_button(
                SharedString::from(format!("settings-ext-appr-{idx}-once")),
                tr_str(&lang, "仅允许本次", "Allow Once"),
                true,
                false,
                false,
                pal,
                move |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::ResolveExtensionApproval {
                        approval_id: aid_once.clone(),
                        decision: "once".to_string(),
                    });
                },
                cx,
            )];
            if appr.allows_always {
                btns.push(pill_button(
                    SharedString::from(format!("settings-ext-appr-{idx}-always")),
                    tr_str(&lang, "永久允许此站点", "Always Allow Site"),
                    false,
                    false,
                    false,
                    pal,
                    move |this: &mut Self, _| {
                        this.emit_event(SettingsBrowserEvent::ResolveExtensionApproval {
                            approval_id: aid_always.clone(),
                            decision: "always".to_string(),
                        });
                    },
                    cx,
                ));
            }
            btns.push(pill_button(
                SharedString::from(format!("settings-ext-appr-{idx}-deny")),
                tr_str(&lang, "拒绝", "Deny"),
                false,
                true,
                false,
                pal,
                move |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::ResolveExtensionApproval {
                        approval_id: aid_deny.clone(),
                        decision: "deny".to_string(),
                    });
                },
                cx,
            ));

            rows.push(
                div()
                    .w_full()
                    .px(px(pal.scaled_px(16.0)))
                    .py(px(pal.scaled_px(10.0)))
                    .flex()
                    .flex_col()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(format!("[{}] {}", appr.kind, appr.origin)),
                    )
                    .when(!appr.summary.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(pal.scaled_px(11.5)))
                                .text_color(ob.text_muted())
                                .child(appr.summary.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(pal.scaled_px(6.0)))
                            .children(btns),
                    )
                    .into_any_element(),
            );
        }

        // 4. Synced Allowed/Blocked origins & Shared Chrome Tabs summary
        let allowed_summary = if ext.synced_allowed_origins.is_empty() {
            tr_str(&lang, "无", "None").to_string()
        } else {
            ext.synced_allowed_origins
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        let blocked_summary = if ext.synced_blocked_origins.is_empty() {
            tr_str(&lang, "无", "None").to_string()
        } else {
            ext.synced_blocked_origins
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        rows.push(
            div()
                .w_full()
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(11.0)))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_secondary())
                        .child(if is_zh {
                            format!(
                                "已同步白名单（{}）：{allowed_summary}",
                                ext.synced_allowed_origins.len()
                            )
                        } else {
                            format!(
                                "Synced Allowed Origins ({}): {allowed_summary}",
                                ext.synced_allowed_origins.len()
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_secondary())
                        .child(if is_zh {
                            format!(
                                "已同步黑名单（{}）：{blocked_summary}",
                                ext.synced_blocked_origins.len()
                            )
                        } else {
                            format!(
                                "Synced Blocked Origins ({}): {blocked_summary}",
                                ext.synced_blocked_origins.len()
                            )
                        }),
                )
                .into_any_element(),
        );

        settings_section_block(
            tr_str(&lang, "Chrome 扩展", "Chrome Extension"),
            Some(tr_str(
                &lang,
                "通过本机回环桥接安全连接 Fabushi Chrome 扩展：同步站点白名单/黑名单、跨端审批与数字匹配登录验证；密码输入始终保留在 Chrome 本地。",
                "Securely links the Fabushi Chrome Extension over local loopback: syncs allowed/blocked origins, cross-end approvals, and 3-choice sign-in verification; credentials never leave Chrome.",
            )),
            pal,
            settings_group_card(pal, rows),
        )
        .into_any_element()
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

fn format_keepalive_expiry_label(
    earliest_expiry_secs: Option<i64>,
    has_session_only: bool,
    is_zh: bool,
) -> String {
    if let Some(exp) = earliest_expiry_secs {
        let now = chrono::Utc::now().timestamp();
        let rem = exp - now;
        if rem <= 0 {
            return if is_zh {
                "会话即将/已过期".to_string()
            } else {
                "Expired / expiring".to_string()
            };
        }
        let hours = rem / 3600;
        let days = hours / 24;
        if days >= 2 {
            return if is_zh {
                format!("约 {days} 天后过期")
            } else {
                format!("Expires in ~{days}d")
            };
        }
        if hours >= 1 {
            return if is_zh {
                format!("约 {hours} 小时后过期")
            } else {
                format!("Expires in ~{hours}h")
            };
        }
        let mins = (rem / 60).max(1);
        return if is_zh {
            format!("约 {mins} 分钟后过期")
        } else {
            format!("Expires in ~{mins}m")
        };
    }
    if has_session_only {
        if is_zh {
            "会话型登录态（自动保活）".to_string()
        } else {
            "Session-only auth (keep-alive)".to_string()
        }
    } else if is_zh {
        "持久登录态".to_string()
    } else {
        "Persistent login".to_string()
    }
}

impl SettingsBrowserSections {
    fn render_session_keepalive_section(&self, cx: &mut Context<Self>) -> AnyElement {
        use bot_browser::session_keepalive::KeepAliveHealth;

        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let ka = &self.prefs.session_keepalive;
        let sites = &self.snapshot.keepalive_sites;
        let busy = self.snapshot.keepalive_busy;

        let needs_reauth_cnt = sites
            .iter()
            .filter(|s| s.status == KeepAliveHealth::NeedsReauth)
            .count();
        let active_cnt = sites
            .iter()
            .filter(|s| !s.paused && s.status != KeepAliveHealth::NeedsReauth)
            .count();

        let (badge_text, badge_color) = if !ka.enabled {
            (
                tr_str(&lang, "已关闭", "Disabled").to_string(),
                ob.text_muted(),
            )
        } else if busy {
            (
                tr_str(&lang, "正在后台刷新…", "Refreshing…").to_string(),
                ob.accent(),
            )
        } else if needs_reauth_cnt > 0 {
            (
                if is_zh {
                    format!("{needs_reauth_cnt} 个站点需重新登录")
                } else {
                    format!("{needs_reauth_cnt} need re-login")
                },
                ob.warning(),
            )
        } else {
            (
                if is_zh {
                    format!("自动保活中 · {active_cnt} 个站点")
                } else {
                    format!("Active · {active_cnt} site(s)")
                },
                ob.success(),
            )
        };

        let interval_choices: &[(u32, &str, &str)] = &[
            (60, "每 1 小时", "1h"),
            (180, "每 3 小时", "3h"),
            (360, "每 6 小时", "6h"),
            (720, "每 12 小时", "12h"),
        ];
        let current_interval = ka.clamped_interval_minutes();
        let interval_pills: Vec<AnyElement> = interval_choices
            .iter()
            .map(|&(mins, zh_lbl, en_lbl)| {
                let selected = current_interval == mins;
                pill_button(
                    SharedString::from(format!("settings-browser-ka-interval-{mins}")),
                    if is_zh { zh_lbl } else { en_lbl },
                    selected,
                    false,
                    !ka.enabled,
                    pal,
                    move |this: &mut Self, _| {
                        this.prefs.session_keepalive.interval_minutes = mins;
                        this.emit_prefs_changed();
                    },
                    cx,
                )
            })
            .collect();

        let header_row = div()
            .w_full()
            .px(px(14.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(tg_icon_rgba(IconName::ClockSending, 15.0, ob.accent()))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        &lang,
                                        "登录态自动刷新保活",
                                        "Automatic Session Keep-Alive",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(rgba(
                                ((badge_color.r * 255.0) as u32) << 24
                                    | ((badge_color.g * 255.0) as u32) << 16
                                    | ((badge_color.b * 255.0) as u32) << 8
                                    | 0x26,
                            ))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(badge_color)
                            .child(badge_text),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(
                        &lang,
                        "在网站会话过期前通过后台静默访问自动续期滑动登录态，并将刷新后的新 Cookie 同步至云端；若站点要求扫码/MFA/验证码，会诚实标记“需重新登录”而不会强行绕过。",
                        "Quietly refreshes sliding-expiration site sessions before expiry and syncs renewed cookies to the cloud. Sites requiring QR/MFA/CAPTCHA are honestly marked Needs Re-login.",
                    )),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(pill_button(
                        "settings-browser-ka-refresh-all-btn",
                        if busy {
                            tr_str(&lang, "正在刷新登录态…", "Refreshing Sessions…")
                        } else {
                            tr_str(&lang, "立即刷新全部登录态", "Refresh All Sessions Now")
                        },
                        true,
                        false,
                        busy || sites.is_empty(),
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::RefreshAllKeepAliveSessions);
                        },
                        cx,
                    )),
            )
            .into_any_element();

        let mut rows: Vec<AnyElement> = vec![
            header_row,
            settings_toggle_row(
                IconName::ClockSending,
                tr_str(&lang, "开启登录态后台自动刷新保活", "Enable background session keep-alive"),
                Some(tr_str(
                    &lang,
                    "定期在后台隐藏标签页中轻触已登录站点，保持滑动有效期登录态不掉线。",
                    "Periodically touch signed-in sites in hidden tabs to renew sliding-expiration sessions.",
                )),
                ka.enabled,
                pal,
                |this| {
                    this.prefs.session_keepalive.enabled = !this.prefs.session_keepalive.enabled;
                    this.emit_prefs_changed();
                },
                cx,
            ),
        ];

        if ka.enabled {
            rows.push(settings_static_row(
                tr_str(&lang, "保活刷新间隔", "Keep-alive refresh interval"),
                Some(tr_str(
                    &lang,
                    "每隔多长时间检查一次并提前续期临近过期的网站登录态（单站点内置 30 分钟冷却保护）。",
                    "How often to check and proactively renew expiring sessions (with a 30-minute per-site cooldown).",
                )),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .children(interval_pills),
                pal,
            ));
            rows.push(settings_toggle_row(
                IconName::Lock,
                tr_str(
                    &lang,
                    "同时保活指纹浏览器多账号登录态",
                    "Also keep fingerprint browser multi-account logins alive",
                ),
                Some(tr_str(
                    &lang,
                    "严格在各指纹环境自身的隔离 Cookie 分区与加密代理隧道内刷新，绝不跨账号串通。",
                    "Refreshes strictly inside each fingerprint profile's isolated cookie partition and sealed proxy tunnel.",
                )),
                ka.keep_alive_fingerprint_profiles,
                pal,
                |this| {
                    this.prefs.session_keepalive.keep_alive_fingerprint_profiles =
                        !this.prefs.session_keepalive.keep_alive_fingerprint_profiles;
                    this.emit_prefs_changed();
                },
                cx,
            ));
        }

        if sites.is_empty() {
            rows.push(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(
                        &lang,
                        "尚未检测到需要保活的已登录站点。在内置浏览器或指纹环境中登录网站后，这里会自动展示各站点的登录态健康状态与到期时间。",
                        "No signed-in sites tracked yet. After signing into websites in the built-in or fingerprint browser, session health and expiry will appear here.",
                    ))
                    .into_any_element(),
            );
        } else {
            for (idx, site) in sites.iter().take(12).enumerate() {
                let profile_label = if site.profile_id == "default" {
                    tr_str(&lang, "默认浏览器", "Default").to_string()
                } else {
                    self.snapshot
                        .fingerprint_profiles
                        .iter()
                        .find(|p| p.id == site.profile_id)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| site.profile_id.clone())
                };
                let (st_label, st_color) = match site.status {
                    KeepAliveHealth::Healthy => (
                        tr_str(&lang, "正常保活", "Healthy"),
                        ob.success(),
                    ),
                    KeepAliveHealth::ExpiringSoon => (
                        tr_str(&lang, "即将过期", "Expiring Soon"),
                        ob.warning(),
                    ),
                    KeepAliveHealth::Refreshing => (
                        tr_str(&lang, "刷新中…", "Refreshing…"),
                        ob.accent(),
                    ),
                    KeepAliveHealth::NeedsReauth => (
                        tr_str(&lang, "需重新登录", "Needs Re-login"),
                        ob.danger(),
                    ),
                    KeepAliveHealth::Paused => (
                        tr_str(&lang, "已暂停", "Paused"),
                        ob.text_muted(),
                    ),
                };
                let expiry_txt = format_keepalive_expiry_label(
                    site.earliest_auth_expiry_secs,
                    site.has_session_only_auth,
                    is_zh,
                );
                let mut detail_line = format!(
                    "{} · {}",
                    if is_zh {
                        format!("{} 个鉴权 Cookie", site.auth_cookie_count)
                    } else {
                        format!("{} auth cookie(s)", site.auth_cookie_count)
                    },
                    expiry_txt
                );
                if let Some(ref err) = site.last_error {
                    if !err.trim().is_empty() {
                        detail_line.push_str(&format!(" · {err}"));
                    }
                }
                let pid_ref = site.profile_id.clone();
                let dom_ref = site.site_domain.clone();
                let pid_tog = site.profile_id.clone();
                let dom_tog = site.site_domain.clone();

                rows.push(
                    div()
                        .id(SharedString::from(format!("settings-ka-site-row-{idx}")))
                        .w_full()
                        .px(px(14.0))
                        .py(px(10.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(pal.text_primary))
                                                .child(site.site_domain.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded_full()
                                                .bg(ob.bg_control())
                                                .border_1()
                                                .border_color(ob.border_hairline())
                                                .text_size(px(10.0))
                                                .text_color(ob.text_secondary())
                                                .child(profile_label),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded_full()
                                                .bg(rgba(
                                                    ((st_color.r * 255.0) as u32) << 24
                                                        | ((st_color.g * 255.0) as u32) << 16
                                                        | ((st_color.b * 255.0) as u32) << 8
                                                        | 0x24,
                                                ))
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(st_color)
                                                .child(st_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(detail_line),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(pill_button(
                                    SharedString::from(format!("settings-ka-refresh-{idx}")),
                                    tr_str(&lang, "刷新", "Refresh"),
                                    false,
                                    false,
                                    busy,
                                    pal,
                                    move |this: &mut Self, _| {
                                        this.emit_event(
                                            SettingsBrowserEvent::RefreshSingleKeepAliveSite {
                                                profile_id: pid_ref.clone(),
                                                site_domain: dom_ref.clone(),
                                            },
                                        );
                                    },
                                    cx,
                                ))
                                .child(pill_button(
                                    SharedString::from(format!("settings-ka-pause-{idx}")),
                                    if site.paused {
                                        tr_str(&lang, "恢复", "Resume")
                                    } else {
                                        tr_str(&lang, "暂停", "Pause")
                                    },
                                    false,
                                    false,
                                    false,
                                    pal,
                                    move |this: &mut Self, _| {
                                        this.emit_event(
                                            SettingsBrowserEvent::ToggleKeepAliveSitePaused {
                                                profile_id: pid_tog.clone(),
                                                site_domain: dom_tog.clone(),
                                            },
                                        );
                                    },
                                    cx,
                                )),
                        )
                        .into_any_element(),
                );
            }
        }

        settings_section_block(
            tr_str(&lang, "登录态自动刷新保活", "Session Keep-Alive"),
            Some(tr_str(
                &lang,
                "主动在后台延长活跃网站的滑动登录态并同步到其他设备，减少重复扫码和重新登录。",
                "Proactively renew active sliding-expiration sessions in the background and sync renewed cookies across devices.",
            )),
            pal,
            settings_group_card(pal, rows),
        )
    }
}

impl Render for SettingsBrowserSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let busy = self.snapshot.busy_label.is_some();

        let diag = self.snapshot.diagnostics.as_ref();
        let status = diag
            .map(|d| d.status.clone())
            .unwrap_or(EngineStatus::Unchecked);
        let install_info = diag.map(|d| d.install_info.clone());
        let expected_ver = install_info
            .as_ref()
            .map(|i| i.expected_version.clone())
            .unwrap_or_else(bot_browser::engine::expected_engine_version);
        let target_key = install_info
            .as_ref()
            .and_then(|i| i.target_key.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let is_installed = install_info.as_ref().is_some_and(|i| i.installed);
        let disk_bytes = install_info.as_ref().map(|i| i.disk_bytes).unwrap_or(0);
        let is_env_override = install_info.as_ref().is_some_and(|i| i.is_env_override);
        let chromium_major = diag.map(|d| d.chromium_major).unwrap_or(0);
        let engine_pid = diag.map(|d| d.engine_pid).unwrap_or(0);
        let tab_count = diag.map(|d| d.tab_count).unwrap_or(0);
        let history_count = diag.map(|d| d.history_count).unwrap_or(0);

        let using_native_wk = matches!(
            crate::views::browser::BrowserEngineKind::from_preference_with_cef_available(
                &self.prefs.preferred_engine,
                false,
                is_installed,
            ),
            crate::views::browser::BrowserEngineKind::WkWebView
        );

        let (engine_title, status_badge_text, status_badge_color, failure_detail) =
            if using_native_wk {
                (
                    tr_str(&lang, "系统原生 WebKit 引擎", "Native macOS WebKit Engine"),
                    tr_str(&lang, "已就绪 · 硬件视频解码", "Ready · Hardware Video").to_string(),
                    ob.success(),
                    None,
                )
            } else {
                let (badge_text, badge_color, fail_detail) = match &status {
                    EngineStatus::Ready => {
                        let txt = if chromium_major > 0 {
                            if is_zh {
                                format!("运行中 · Chromium {chromium_major}")
                            } else {
                                format!("Running · Chromium {chromium_major}")
                            }
                        } else {
                            tr_str(&lang, "运行中", "Running").to_string()
                        };
                        (txt, ob.success(), None)
                    }
                    EngineStatus::Connecting => (
                        tr_str(&lang, "正在启动引擎…", "Starting engine…").to_string(),
                        ob.accent(),
                        None,
                    ),
                    EngineStatus::Downloading {
                        downloaded_bytes,
                        total_bytes,
                    } => {
                        let done_mb = (*downloaded_bytes as f64 / 1_000_000.0).floor() as u64;
                        let txt = match total_bytes.filter(|&t| t > 0) {
                            Some(tot) => {
                                let tot_mb = ((tot as f64 / 1_000_000.0).round() as u64).max(1);
                                if is_zh {
                                    format!("正在下载 ({done_mb} / {tot_mb} MB)…")
                                } else {
                                    format!("Downloading ({done_mb} / {tot_mb} MB)…")
                                }
                            }
                            None => {
                                if is_zh {
                                    format!("正在下载 ({done_mb} MB)…")
                                } else {
                                    format!("Downloading ({done_mb} MB)…")
                                }
                            }
                        };
                        (txt, ob.accent(), None)
                    }
                    EngineStatus::Verifying => (
                        tr_str(&lang, "正在校验与解压…", "Verifying & unpacking…").to_string(),
                        ob.accent(),
                        None,
                    ),
                    EngineStatus::Paused(reason) => (
                        reason.describe(is_zh).to_string(),
                        ob.warning(),
                        None,
                    ),
                    EngineStatus::Installed => (
                        tr_str(&lang, "已安装（待机）", "Installed (idle)").to_string(),
                        ob.text_secondary(),
                        None,
                    ),
                    EngineStatus::NotInstalled | EngineStatus::Unchecked => (
                        tr_str(&lang, "未安装", "Not installed").to_string(),
                        ob.text_muted(),
                        None,
                    ),
                    EngineStatus::Failed(failure) => (
                        tr_str(&lang, "启动异常", "Error").to_string(),
                        ob.danger(),
                        Some((failure.fault.describe(is_zh), failure.detail.clone())),
                    ),
                    EngineStatus::Unsupported => (
                        tr_str(&lang, "当前平台不支持", "Unsupported platform").to_string(),
                        ob.text_muted(),
                        None,
                    ),
                };
                (
                    tr_str(&lang, "Fabushi Chromium 引擎", "Fabushi Chromium Engine"),
                    badge_text,
                    badge_color,
                    fail_detail,
                )
            };

        let engine_subtitle = if using_native_wk {
            if is_zh {
                "直接使用 macOS 原生 WebKit：内置 H.264 / HEVC / AAC / MP4 / HLS 硬件视频解码、原生 Passkeys、文件上传与下载、多标签页，零额外下载。".to_string()
            } else {
                "Uses macOS Native WebKit: hardware H.264/HEVC/AAC/MP4/HLS video playback, native Passkeys, file uploads/downloads, and multi-tab browsing with zero extra download.".to_string()
            }
        } else if matches!(status, EngineStatus::Ready) {
            if is_zh {
                format!(
                    "CEF {expected_ver} ({target_key}) · PID {engine_pid} · {tab_count} 个标签页 · 磁盘占用 {}",
                    format_bytes_human(disk_bytes)
                )
            } else {
                format!(
                    "CEF {expected_ver} ({target_key}) · PID {engine_pid} · {tab_count} tabs · {}",
                    format_bytes_human(disk_bytes)
                )
            }
        } else if is_installed {
            let suffix = if is_env_override {
                tr_str(&lang, "环境变量指定", "env override").to_string()
            } else {
                format_bytes_human(disk_bytes)
            };
            if is_zh {
                format!("CEF {expected_ver} ({target_key}) · 已就绪 · {suffix}")
            } else {
                format!("CEF {expected_ver} ({target_key}) · Ready · {suffix}")
            }
        } else if is_zh {
            format!("独立 CEF 156 Chromium 渲染引擎（约 {ENGINE_DOWNLOAD_MB} MB，多账号共享安装）")
        } else {
            format!("Out-of-process CEF 156 Chromium engine (~{ENGINE_DOWNLOAD_MB} MB, shared across accounts)")
        };

        let is_downloading_or_busy = busy
            || matches!(
                status,
                EngineStatus::Downloading { .. }
                    | EngineStatus::Verifying
                    | EngineStatus::Connecting
            );

        // Action bar inside the Engine card
        let mut engine_actions: Vec<AnyElement> = Vec::new();
        if using_native_wk {
            engine_actions.push(pill_button(
                "settings-browser-open-btn",
                tr_str(&lang, "打开浏览器", "Open Browser"),
                true,
                false,
                false,
                pal,
                |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::OpenBrowserWorkspace);
                },
                cx,
            ));
            if is_installed && !is_env_override {
                if self.confirm_uninstall {
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-confirm-btn",
                        tr_str(&lang, "确认清理 CEF 缓存", "Confirm Remove CEF"),
                        false,
                        true,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = false;
                            this.emit_event(SettingsBrowserEvent::UninstallEngine);
                        },
                        cx,
                    ));
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-cancel-btn",
                        tr_str(&lang, "取消", "Cancel"),
                        false,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = false;
                        },
                        cx,
                    ));
                } else {
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-btn",
                        tr_str(&lang, "清理旧版 CEF 释放空间", "Remove CEF Cache"),
                        false,
                        true,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = true;
                        },
                        cx,
                    ));
                }
            }
        } else {
            match &status {
                EngineStatus::Ready => {
                    engine_actions.push(pill_button(
                        "settings-browser-open-btn",
                        tr_str(&lang, "打开浏览器", "Open Browser"),
                        true,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::OpenBrowserWorkspace);
                        },
                        cx,
                    ));
                    engine_actions.push(pill_button(
                        "settings-browser-restart-btn",
                        tr_str(&lang, "重启引擎", "Restart Engine"),
                        false,
                        false,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = false;
                            this.emit_event(SettingsBrowserEvent::RestartEngine);
                        },
                        cx,
                    ));
                }
                EngineStatus::Installed => {
                    engine_actions.push(pill_button(
                        "settings-browser-open-btn",
                        tr_str(&lang, "打开浏览器", "Open Browser"),
                        true,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::OpenBrowserWorkspace);
                        },
                        cx,
                    ));
                    engine_actions.push(pill_button(
                        "settings-browser-start-btn",
                        tr_str(&lang, "立即启动", "Start Engine"),
                        false,
                        false,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::DownloadOrStartEngine);
                        },
                        cx,
                    ));
                }
                EngineStatus::Failed(_) => {
                    engine_actions.push(pill_button(
                        "settings-browser-retry-btn",
                        tr_str(&lang, "重试启动", "Retry"),
                        true,
                        false,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::DownloadOrStartEngine);
                        },
                        cx,
                    ));
                }
                EngineStatus::Unsupported => {}
                _ => {
                    engine_actions.push(pill_button(
                        "settings-browser-install-btn",
                        if is_downloading_or_busy {
                            tr_str(&lang, "处理中…", "Working…")
                        } else {
                            tr_str(&lang, "下载并安装引擎", "Download Engine")
                        },
                        true,
                        false,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::DownloadOrStartEngine);
                        },
                        cx,
                    ));
                }
            }

            if (is_installed || matches!(status, EngineStatus::Failed(_))) && !is_env_override {
                engine_actions.push(pill_button(
                    "settings-browser-reinstall-btn",
                    tr_str(&lang, "修复并重装", "Repair & Reinstall"),
                    false,
                    false,
                    is_downloading_or_busy,
                    pal,
                    |this: &mut Self, _| {
                        this.confirm_uninstall = false;
                        this.emit_event(SettingsBrowserEvent::ReinstallEngine);
                    },
                    cx,
                ));
                if self.confirm_uninstall {
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-confirm-btn",
                        tr_str(&lang, "确认卸载引擎", "Confirm Uninstall"),
                        false,
                        true,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = false;
                            this.emit_event(SettingsBrowserEvent::UninstallEngine);
                        },
                        cx,
                    ));
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-cancel-btn",
                        tr_str(&lang, "取消", "Cancel"),
                        false,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = false;
                        },
                        cx,
                    ));
                } else {
                    engine_actions.push(pill_button(
                        "settings-browser-uninstall-btn",
                        tr_str(&lang, "卸载释放空间", "Uninstall"),
                        false,
                        true,
                        is_downloading_or_busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_uninstall = true;
                        },
                        cx,
                    ));
                }
            }
        }

        // macOS engine selector pills (Chromium CEF primary default vs Native WebKit fallback)
        let macos_engine_switcher: Option<AnyElement> = cfg!(target_os = "macos").then(|| {
            let options: [(&'static str, &'static str, &'static str, bool); 2] = [
                (
                    "cef",
                    "Fabushi Chromium CEF（推荐）",
                    "Fabushi Chromium CEF (Recommended)",
                    !using_native_wk,
                ),
                (
                    "wkwebview",
                    "原生 WebKit（兼容回落）",
                    "Native WebKit (Fallback)",
                    using_native_wk,
                ),
            ];
            let pills: Vec<AnyElement> = options
                .into_iter()
                .map(|(id_val, zh_label, en_label, selected)| {
                    let hover_bg = ob.bg_control_hover();
                    div()
                        .id(SharedString::from(format!("settings-browser-engine-{id_val}")))
                        .cursor_pointer()
                        .h(px(pal.scaled_px(27.0)))
                        .px(px(pal.scaled_px(10.0)))
                        .rounded(px(pal.scaled_px(7.0)))
                        .bg(if selected {
                            ob.surface_light()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(if selected {
                            ob.surface_light()
                        } else {
                            ob.border_hairline()
                        })
                        .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
                        .flex()
                        .items_center()
                        .text_size(px(pal.scaled_px(11.5)))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if selected {
                            ob.text_on_light()
                        } else {
                            ob.text_primary()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.confirm_uninstall = false;
                                if !selected {
                                    this.prefs.preferred_engine = id_val.to_string();
                                    this.emit_prefs_changed();
                                    cx.notify();
                                }
                            }),
                        )
                        .child(if is_zh { zh_label } else { en_label })
                        .into_any_element()
                })
                .collect();

            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(pal.scaled_px(8.0)))
                .child(
                    div()
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.text_secondary())
                        .child(tr_str(&lang, "渲染内核", "Engine")),
                )
                .children(pills)
                .into_any_element()
        });

        let engine_header_row = div()
            .w_full()
            .px(px(pal.scaled_px(16.0)))
            .py(px(pal.scaled_px(14.0)))
            .flex()
            .flex_col()
            .gap(px(pal.scaled_px(10.0)))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(pal.scaled_px(12.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_start()
                            .gap(px(pal.scaled_px(10.0)))
                            .child(
                                div().pt(px(2.0)).child(tg_icon_rgba(
                                    IconName::CommunityGlobe,
                                    pal.scaled_px(17.0),
                                    status_badge_color,
                                )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(pal.scaled_px(8.0)))
                                            .child(
                                                div()
                                                    .text_size(px(pal.scaled_px(13.5)))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(engine_title),
                                            )
                                            .child(
                                                div()
                                                    .px(px(pal.scaled_px(7.0)))
                                                    .py(px(pal.scaled_px(2.0)))
                                                    .rounded_full()
                                                    .bg(ob.bg_control())
                                                    .border_1()
                                                    .border_color(ob.border_hairline())
                                                    .text_size(px(pal.scaled_px(11.0)))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(status_badge_color)
                                                    .child(status_badge_text),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(pal.scaled_px(12.0)))
                                            .text_color(ob.text_muted())
                                            .child(engine_subtitle),
                                    ),
                            ),
                    ),
            )
            .when_some(macos_engine_switcher, |col, switcher| col.child(switcher))
            .when_some(failure_detail, |col, (desc, stderr_opt)| {
                col.child(
                    div()
                        .w_full()
                        .p(px(pal.scaled_px(10.0)))
                        .rounded(px(pal.scaled_px(8.0)))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.danger())
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(pal.scaled_px(12.0)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.danger())
                                .child(desc),
                        )
                        .when_some(stderr_opt, |box_col, detail| {
                            box_col.child(
                                div()
                                    .text_size(px(pal.scaled_px(11.0)))
                                    .text_color(ob.text_muted())
                                    .child(detail),
                            )
                        }),
                )
            })
            .when(!engine_actions.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(pal.scaled_px(8.0)))
                        .children(engine_actions),
                )
            })
            .into_any_element();

        // Section 2: Default search engine selector pills
        let current_engine = SearchEngine::from_id(&self.prefs.default_search_engine);
        let search_engine_pills: Vec<AnyElement> = SearchEngine::ALL
            .iter()
            .copied()
            .map(|eng| {
                let selected = eng == current_engine;
                let id_str = eng.id();
                let label = eng.display_name(is_zh);
                let hover_bg = ob.bg_control_hover();
                div()
                    .id(SharedString::from(format!("settings-browser-se-{id_str}")))
                    .cursor_pointer()
                    .h(px(pal.scaled_px(27.0)))
                    .px(px(pal.scaled_px(10.0)))
                    .rounded(px(pal.scaled_px(7.0)))
                    .bg(if selected {
                        ob.surface_light()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if selected {
                        ob.surface_light()
                    } else {
                        ob.border_hairline()
                    })
                    .hover(move |s| {
                        if selected {
                            s
                        } else {
                            s.bg(hover_bg)
                        }
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        ob.text_on_light()
                    } else {
                        ob.text_primary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.prefs.default_search_engine = id_str.to_string();
                            this.emit_prefs_changed();
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(label)
                    .into_any_element()
            })
            .collect();

        // Section 3: Import from another browser (OpenCode pattern)
        let mut import_rows: Vec<AnyElement> = Vec::new();
        if self.snapshot.detected_browsers.is_empty() {
            import_rows.push(
                settings_static_row(
                    tr_str(
                        &lang,
                        "未检测到本地其他浏览器",
                        "No other local browsers detected",
                    ),
                    Some(tr_str(
                        &lang,
                        "支持 Chrome、Arc、Brave、Edge、Safari、Firefox、Zen 等浏览器的只读快照导入。",
                        "Supports read-only snapshot import from Chrome, Arc, Brave, Edge, Safari, Firefox, Zen, and more.",
                    )),
                    pill_button(
                        "settings-browser-rescan-btn",
                        tr_str(&lang, "重新扫描", "Rescan"),
                        false,
                        false,
                        busy,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::RefreshState);
                        },
                        cx,
                    ),
                    pal,
                ),
            );
        } else {
            let multi_browser = self.snapshot.detected_browsers.len() > 1;
            let _ = multi_browser;
            let mut row_idx = 0usize;
            for browser in &self.snapshot.detected_browsers {
                let show_profile_name = browser.profiles.len() > 1;
                for profile in &browser.profiles {
                    row_idx += 1;
                    let title = if show_profile_name {
                        format!("{} ({})", browser.name, profile.name)
                    } else {
                        browser.name.clone()
                    };
                    let mut caps: Vec<&str> = Vec::new();
                    if profile.history_db.is_some() {
                        caps.push(tr_str(&lang, "浏览历史", "History"));
                    }
                    if profile.cookies_db.is_some() {
                        caps.push("Cookies");
                    }
                    let subtitle = if caps.is_empty() {
                        profile.directory.display().to_string()
                    } else if is_zh {
                        format!("可安全只读导入：{}", caps.join(" · "))
                    } else {
                        format!("Read-only snapshot import: {}", caps.join(" · "))
                    };

                    let bid = browser.id.clone();
                    let bname = browser.name.clone();
                    let pid = profile.id.clone();
                    let pname = profile.name.clone();
                    import_rows.push(settings_static_row(
                        &title,
                        Some(&subtitle),
                        pill_button(
                            SharedString::from(format!("settings-browser-import-{row_idx}")),
                            tr_str(&lang, "导入", "Import"),
                            false,
                            false,
                            busy,
                            pal,
                            move |this: &mut Self, _| {
                                this.emit_event(SettingsBrowserEvent::ImportBrowserProfile {
                                    browser_id: bid.clone(),
                                    browser_name: bname.clone(),
                                    profile_id: pid.clone(),
                                    profile_name: pname.clone(),
                                });
                            },
                            cx,
                        ),
                        pal,
                    ));
                }
            }
        }

        import_rows.push(settings_action_row_desc(
            Some(IconName::FileDoc),
            tr_str(&lang, "导入 Cookie 文件", "Import cookie file"),
            Some(tr_str(
                &lang,
                "支持浏览器扩展或 Playwright 导出的 Netscape cookies.txt / JSON 文件。",
                "Import Netscape cookies.txt or JSON files exported from browser extensions or Playwright.",
            )),
            tr_str(&lang, "选择文件", "Import"),
            pal,
            false,
            |this| {
                this.emit_event(SettingsBrowserEvent::ImportCookieFile);
            },
            cx,
        ));

        // Status notice banner (import feedback / clear feedback / diagnostics copy)
        let notice_banner = self.snapshot.status_notice.as_ref().map(|(is_err, msg)| {
            let color = if *is_err { ob.danger() } else { ob.success() };
            div()
                .w_full()
                .px(px(pal.scaled_px(14.0)))
                .py(px(pal.scaled_px(10.0)))
                .rounded(px(pal.scaled_px(10.0)))
                .bg(settings_card_bg(pal))
                .border_1()
                .border_color(color)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(pal.scaled_px(10.0)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(pal.scaled_px(12.5)))
                        .text_color(color)
                        .child(msg.clone()),
                )
                .child(
                    div()
                        .id("settings-browser-notice-dismiss")
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.snapshot.status_notice = None;
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .child(tr_str(&lang, "关闭", "Dismiss")),
                )
                .into_any_element()
        });

        // Section 4: Collapsible Advanced disclosure (OpenCode pattern)
        let advanced_header = {
            let hover_bg = ob.hover();
            div()
                .id("settings-browser-advanced-toggle")
                .cursor_pointer()
                .w_full()
                .min_h(px(pal.scaled_px(56.0)))
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(12.0)))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(pal.scaled_px(12.0)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_expanded = !this.advanced_expanded;
                        this.confirm_clear_all = false;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(pal.scaled_px(10.0)))
                        .child(tg_icon_rgba(
                            if self.advanced_expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            pal.scaled_px(14.0),
                            ob.text_muted(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(13.5)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(&lang, "高级选项", "Advanced")),
                                )
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(12.0)))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            &lang,
                                            "站点权限、浏览数据清理、远程登录同步与引擎诊断",
                                            "Site permissions, browsing data, remote sign-ins, and engine diagnostics",
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_muted())
                        .child(if self.advanced_expanded {
                            tr_str(&lang, "收起", "Hide")
                        } else {
                            tr_str(&lang, "展开", "Show")
                        }),
                )
        };

        let advanced_body = self.advanced_expanded.then(|| {
            // 4a. Site Permissions rows
            let mut perm_rows: Vec<AnyElement> = Vec::new();
            if self.snapshot.site_permissions.is_empty() {
                perm_rows.push(
                    div()
                        .w_full()
                        .px(px(pal.scaled_px(16.0)))
                        .py(px(pal.scaled_px(12.0)))
                        .text_size(px(pal.scaled_px(12.5)))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            &lang,
                            "暂无已保存的站点权限（访问网站请求摄像头、位置、通知等权限并选择“始终允许/阻止”后会显示在此处）。",
                            "No saved site permissions yet. Persistent Allow/Block decisions will appear here.",
                        ))
                        .into_any_element(),
                );
            } else {
                for (idx, dec) in self.snapshot.site_permissions.iter().enumerate() {
                    let origin = dec.origin.clone();
                    let perm = dec.permission;
                    let is_allow = dec.setting == SiteSetting::Allow;
                    let next_setting = if is_allow {
                        SiteSetting::Block
                    } else {
                        SiteSetting::Allow
                    };
                    let origin_toggle = origin.clone();
                    let origin_remove = origin.clone();
                    let perm_label = perm.display_label(is_zh);
                    let sub = if is_allow {
                        if is_zh {
                            format!("{perm_label} · 已允许")
                        } else {
                            format!("{perm_label} · Allowed")
                        }
                    } else if is_zh {
                        format!("{perm_label} · 已阻止")
                    } else {
                        format!("{perm_label} · Blocked")
                    };
                    perm_rows.push(settings_static_row(
                        &origin,
                        Some(&sub),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(pal.scaled_px(6.0)))
                            .child(pill_button(
                                SharedString::from(format!("settings-browser-perm-toggle-{idx}")),
                                if is_allow {
                                    tr_str(&lang, "改为阻止", "Block")
                                } else {
                                    tr_str(&lang, "改为允许", "Allow")
                                },
                                false,
                                false,
                                false,
                                pal,
                                move |this: &mut Self, _| {
                                    this.emit_event(SettingsBrowserEvent::SetSitePermission {
                                        origin: origin_toggle.clone(),
                                        permission: perm,
                                        setting: next_setting,
                                    });
                                },
                                cx,
                            ))
                            .child(pill_button(
                                SharedString::from(format!("settings-browser-perm-rm-{idx}")),
                                tr_str(&lang, "移除", "Remove"),
                                false,
                                true,
                                false,
                                pal,
                                move |this: &mut Self, _| {
                                    this.emit_event(SettingsBrowserEvent::RemoveSitePermission {
                                        origin: origin_remove.clone(),
                                        permission: perm,
                                    });
                                },
                                cx,
                            )),
                        pal,
                    ));
                }
            }
            perm_rows.push(
                div()
                    .w_full()
                    .px(px(pal.scaled_px(16.0)))
                    .py(px(pal.scaled_px(10.0)))
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        &lang,
                        "说明：AI 助手或隔离标签页会重新询问权限；清理浏览数据会保留此处已保存的站点权限。",
                        "Note: Agent and isolated tabs always ask again. Clearing browsing data keeps saved site permissions.",
                    ))
                    .into_any_element(),
            );

            // 4b. Browser Data summary & clear buttons
            let cookie_summary = match self.snapshot.cookie_count {
                Some(n) => {
                    if is_zh {
                        format!("{n} 个 Cookie")
                    } else {
                        format!("{n} cookies")
                    }
                }
                None => tr_str(&lang, "引擎未启动时暂不统计 Cookie", "Cookies counted when running")
                    .to_string(),
            };
            let history_summary = if is_zh {
                format!("{history_count} 条浏览历史")
            } else {
                format!("{history_count} history entries")
            };
            let data_subtitle = format!("{cookie_summary} · {history_summary}");

            let clear_controls: AnyElement = if self.confirm_clear_all {
                div()
                    .flex()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(pill_button(
                        "settings-browser-clear-all-confirm",
                        tr_str(&lang, "确认全部清除", "Confirm Clear"),
                        false,
                        true,
                        busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_clear_all = false;
                            this.emit_event(SettingsBrowserEvent::ClearAllBrowsingData);
                        },
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-clear-all-cancel",
                        tr_str(&lang, "取消", "Cancel"),
                        false,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_clear_all = false;
                        },
                        cx,
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(pill_button(
                        "settings-browser-clear-history",
                        tr_str(&lang, "清除历史", "Clear History"),
                        false,
                        false,
                        busy || history_count == 0,
                        pal,
                        |this: &mut Self, _| {
                            this.emit_event(SettingsBrowserEvent::ClearHistoryOnly);
                        },
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-clear-all",
                        tr_str(&lang, "清除浏览数据", "Clear Browsing Data"),
                        false,
                        true,
                        busy,
                        pal,
                        |this: &mut Self, _| {
                            this.confirm_clear_all = true;
                        },
                        cx,
                    ))
                    .into_any_element()
            };

            // 4c. Diagnostics info
            let sock_display = diag
                .and_then(|d| d.socket_path.as_ref())
                .map(|p| {
                    let len = p.as_os_str().len();
                    format!("{} ({len}/{SOCKET_PATH_MAX} B)", p.display())
                })
                .unwrap_or_else(|| tr_str(&lang, "尚未创建", "Not created yet").to_string());
            let profile_display = diag
                .map(|d| d.profile_dir.display().to_string())
                .unwrap_or_else(|| "—".to_string());
            let log_display = diag
                .map(|d| d.host_log_path.display().to_string())
                .unwrap_or_else(|| "—".to_string());
            let stderr_display = diag.and_then(|d| d.recent_stderr.clone());

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(pal.scaled_px(16.0)))
                .pt(px(pal.scaled_px(12.0)))
                .child(settings_group_card(
                    pal,
                    vec![settings_toggle_row(
                        IconName::Lock,
                        tr_str(
                            &lang,
                            "与远程服务器共享登录状态",
                            "Share sign-ins with remote servers",
                        ),
                        Some(tr_str(
                            &lang,
                            "在本地与远程云电脑浏览器分区间同步登录 Cookie。",
                            "Mirror sign-in cookies between local and remote server browser partitions.",
                        )),
                        self.prefs.share_signins_with_remote,
                        pal,
                        |this| {
                            this.prefs.share_signins_with_remote =
                                !this.prefs.share_signins_with_remote;
                            this.emit_prefs_changed();
                        },
                        cx,
                    )],
                ))
                .child(settings_section_block(
                    tr_str(&lang, "站点权限", "Site permissions"),
                    None,
                    pal,
                    settings_group_card(pal, perm_rows),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "浏览数据", "Browser data"),
                    Some(tr_str(
                        &lang,
                        "清除所有浏览数据会退出内置浏览器中的所有网站并清空缓存与历史，不影响外部浏览器。",
                        "Clearing browsing data signs you out of sites and deletes cache and history, leaving other browsers untouched.",
                    )),
                    pal,
                    settings_group_card(
                        pal,
                        vec![settings_static_row(
                            tr_str(&lang, "本地浏览数据", "Local browsing data"),
                            Some(&data_subtitle),
                            clear_controls,
                            pal,
                        )],
                    ),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "引擎诊断与日志", "Engine diagnostics"),
                    None,
                    pal,
                    settings_group_card(
                        pal,
                        {
                            let mut rows = vec![
                                settings_info_row(
                                    tr_str(&lang, "引擎版本", "Engine Version"),
                                    &format!("CEF {expected_ver} ({target_key})"),
                                    pal,
                                ),
                                settings_info_row(
                                    tr_str(&lang, "通信套接字", "IPC Socket"),
                                    &sock_display,
                                    pal,
                                ),
                                settings_info_row(
                                    tr_str(&lang, "配置文件目录", "Profile Directory"),
                                    &profile_display,
                                    pal,
                                ),
                                settings_info_row(
                                    tr_str(&lang, "宿主日志", "Engine Log"),
                                    &log_display,
                                    pal,
                                ),
                            ];
                            if let Some(err_tail) = stderr_display {
                                rows.push(settings_info_row(
                                    tr_str(&lang, "最近标准错误", "Recent stderr"),
                                    &err_tail,
                                    pal,
                                ));
                            }
                            rows.push(settings_static_row(
                                tr_str(&lang, "诊断报告", "Diagnostic report"),
                                Some(tr_str(
                                    &lang,
                                    "复制引擎路径、Socket 长度、日志位置和最近错误以便排查问题。",
                                    "Copy engine version, socket path length, log paths, and recent stderr.",
                                )),
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(pal.scaled_px(6.0)))
                                    .child(pill_button(
                                        "settings-browser-diag-refresh",
                                        tr_str(&lang, "刷新", "Refresh"),
                                        false,
                                        false,
                                        false,
                                        pal,
                                        |this: &mut Self, _| {
                                            this.emit_event(SettingsBrowserEvent::RefreshState);
                                        },
                                        cx,
                                    ))
                                    .child(pill_button(
                                        "settings-browser-diag-copy",
                                        tr_str(&lang, "复制诊断信息", "Copy Diagnostics"),
                                        false,
                                        false,
                                        false,
                                        pal,
                                        |this: &mut Self, _| {
                                            this.emit_event(SettingsBrowserEvent::CopyDiagnostics);
                                        },
                                        cx,
                                    )),
                                pal,
                            ));
                            rows
                        },
                    ),
                ))
        });

        let advanced_card = div()
            .w_full()
            .rounded(px(pal.scaled_px(SETTINGS_CARD_RADIUS_PX)))
            .bg(settings_card_bg(pal))
            .border_1()
            .border_color(ob.frame_card_border())
            .overflow_hidden()
            .child(advanced_header);

        // Section 2b: AI Browser Subagent & Domain Policy
        let active_model_label = self
            .prefs
            .browser_subagent_model
            .clone()
            .unwrap_or_else(|| {
                tr_str(&lang, "继承主模型（默认）", "Inherit primary model (default)").to_string()
            });
        let mut model_candidates: Vec<String> = Vec::new();
        for m in &self.snapshot.available_models {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !model_candidates.iter().any(|x| x == trimmed) {
                model_candidates.push(trimmed.to_string());
            }
        }
        if let Some(ref cur) = self.prefs.browser_subagent_model {
            let trimmed = cur.trim();
            if !trimmed.is_empty() && !model_candidates.iter().any(|x| x == trimmed) {
                model_candidates.insert(0, trimmed.to_string());
            }
        }

        let inherit_selected = self.prefs.browser_subagent_model.is_none();
        let mut model_pills: Vec<AnyElement> = Vec::with_capacity(model_candidates.len() + 1);
        model_pills.push(
            div()
                .id("settings-browser-subagent-model-inherit")
                .cursor_pointer()
                .h(px(pal.scaled_px(27.0)))
                .px(px(pal.scaled_px(10.0)))
                .rounded(px(pal.scaled_px(7.0)))
                .bg(if inherit_selected {
                    ob.surface_light()
                } else {
                    ob.bg_control()
                })
                .border_1()
                .border_color(if inherit_selected {
                    ob.surface_light()
                } else {
                    ob.border_hairline()
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(pal.scaled_px(12.0)))
                .font_weight(if inherit_selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if inherit_selected {
                    ob.text_on_light()
                } else {
                    ob.text_primary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.select_subagent_model(None);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(tr_str(
                    &lang,
                    "继承主模型（默认）",
                    "Inherit primary model (default)",
                ))
                .into_any_element(),
        );
        for (idx, model_id) in model_candidates.iter().take(8).enumerate() {
            let selected = self
                .prefs
                .browser_subagent_model
                .as_deref()
                .is_some_and(|cur| cur == model_id);
            let m_clone = model_id.clone();
            let hover_bg = ob.bg_control_hover();
            model_pills.push(
                div()
                    .id(SharedString::from(format!(
                        "settings-browser-subagent-model-{idx}"
                    )))
                    .cursor_pointer()
                    .h(px(pal.scaled_px(27.0)))
                    .px(px(pal.scaled_px(10.0)))
                    .rounded(px(pal.scaled_px(7.0)))
                    .bg(if selected {
                        ob.surface_light()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if selected {
                        ob.surface_light()
                    } else {
                        ob.border_hairline()
                    })
                    .hover(move |s| if selected { s } else { s.bg(hover_bg) })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        ob.text_on_light()
                    } else {
                        ob.text_primary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.select_subagent_model(Some(m_clone.clone()));
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(model_id.clone())
                    .into_any_element(),
            );
        }

        let render_policy_input = |id: &'static str,
                                   field: SettingsBrowserInputField,
                                   draft: &str,
                                   placeholder: &str,
                                   focused: bool,
                                   preedit: Option<&str>,
                                   cx: &mut Context<Self>|
         -> AnyElement {
            let display_text = if focused {
                if let Some(pe) = preedit {
                    format!("{draft}{pe}")
                } else {
                    draft.to_string()
                }
            } else {
                draft.to_string()
            };
            let is_empty = display_text.is_empty();
            div()
                .id(id)
                .flex_1()
                .min_w(px(pal.scaled_px(160.0)))
                .h(px(pal.scaled_px(30.0)))
                .px(px(pal.scaled_px(10.0)))
                .rounded(px(pal.scaled_px(7.0)))
                .bg(ob.bg_control())
                .border_1()
                .border_color(if focused {
                    ob.accent()
                } else {
                    ob.border_strong_hairline()
                })
                .cursor_text()
                .flex()
                .items_center()
                .overflow_hidden()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.focus_input(field);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(if is_empty {
                            ob.text_muted()
                        } else {
                            ob.text_primary()
                        })
                        .child(if is_empty {
                            placeholder.to_string()
                        } else if focused {
                            format!("{display_text}|")
                        } else {
                            display_text
                        }),
                )
                .into_any_element()
        };

        let subagent_model_row = div()
            .w_full()
            .px(px(pal.scaled_px(16.0)))
            .py(px(pal.scaled_px(12.0)))
            .flex()
            .flex_col()
            .gap(px(pal.scaled_px(8.0)))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(pal.scaled_px(8.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(13.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(
                                        &lang,
                                        "浏览器子代理模型",
                                        "Browser subagent model",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh {
                                        format!(
                                            "当前：{active_model_label} · 可指定轻量或视觉模型独立驱动 Fabushi 网页子代理"
                                        )
                                    } else {
                                        format!(
                                            "Active: {active_model_label} · Choose a fast or vision model for the Fabushi browser subagent"
                                        )
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .children(model_pills),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(render_policy_input(
                        "settings-browser-subagent-model-input",
                        SettingsBrowserInputField::SubagentModel,
                        &self.subagent_model_draft,
                        tr_str(
                            &lang,
                            "输入自定义模型 ID（留空则继承主模型）",
                            "Custom model ID (leave blank to inherit primary)",
                        ),
                        self.active_input == SettingsBrowserInputField::SubagentModel,
                        self.ime_preedit.as_deref(),
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-subagent-model-apply",
                        tr_str(&lang, "应用模型", "Apply"),
                        true,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            this.commit_subagent_model_draft();
                        },
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-subagent-model-reset",
                        tr_str(&lang, "恢复继承", "Inherit"),
                        false,
                        false,
                        self.prefs.browser_subagent_model.is_none(),
                        pal,
                        |this: &mut Self, _| {
                            this.select_subagent_model(None);
                        },
                        cx,
                    )),
            )
            .into_any_element();

        let allowlist_items: Vec<AnyElement> = if self.prefs.agent_allowed_origins.is_empty() {
            vec![
                div()
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        &lang,
                        "暂无永久白名单域名。首次访问未知网站时会弹窗向你确认授权。",
                        "No permanent allowed domains yet. First-time visits will ask for approval.",
                    ))
                    .into_any_element(),
            ]
        } else {
            self.prefs
                .agent_allowed_origins
                .iter()
                .enumerate()
                .map(|(idx, rule)| {
                    let rule_remove = rule.clone();
                    div()
                        .w_full()
                        .px(px(pal.scaled_px(10.0)))
                        .py(px(pal.scaled_px(6.0)))
                        .rounded(px(pal.scaled_px(7.0)))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(pal.scaled_px(8.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(pal.scaled_px(12.0)))
                                .text_color(ob.text_primary())
                                .child(rule.clone()),
                        )
                        .child(pill_button(
                            SharedString::from(format!("settings-browser-allow-rm-{idx}")),
                            tr_str(&lang, "移除", "Remove"),
                            false,
                            true,
                            false,
                            pal,
                            move |this: &mut Self, _| {
                                this.remove_allowlist_rule(&rule_remove);
                            },
                            cx,
                        ))
                        .into_any_element()
                })
                .collect()
        };

        let allowlist_row = div()
            .w_full()
            .px(px(pal.scaled_px(16.0)))
            .py(px(pal.scaled_px(12.0)))
            .flex()
            .flex_col()
            .gap(px(pal.scaled_px(8.0)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(13.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tr_str(&lang, "域名白名单", "Allowed domains")),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                &lang,
                                "支持精确域名（docs.rs）、子域通配（*.github.com）或完整 Origin（https://app.example.com:8443）。",
                                "Supports exact host (docs.rs), subdomain wildcard (*.github.com), or explicit origin.",
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(render_policy_input(
                        "settings-browser-allowlist-input",
                        SettingsBrowserInputField::Allowlist,
                        &self.allowlist_draft,
                        tr_str(
                            &lang,
                            "添加白名单，例如 docs.rs 或 *.github.com",
                            "Add allowed domain, e.g. docs.rs or *.github.com",
                        ),
                        self.active_input == SettingsBrowserInputField::Allowlist,
                        self.ime_preedit.as_deref(),
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-allowlist-add",
                        tr_str(&lang, "添加", "Add"),
                        true,
                        false,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            let _ = this.submit_allowlist_draft();
                        },
                        cx,
                    )),
            )
            .when_some(self.allowlist_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.danger())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(pal.scaled_px(6.0)))
                    .children(allowlist_items),
            )
            .into_any_element();

        let blocklist_items: Vec<AnyElement> = if self.prefs.agent_blocked_origins.is_empty() {
            vec![
                div()
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        &lang,
                        "暂无永久黑名单域名。命中黑名单的站点将被直接拒绝，优先级高于白名单。",
                        "No blocked domains yet. Blocked rules always override allowlist entries.",
                    ))
                    .into_any_element(),
            ]
        } else {
            self.prefs
                .agent_blocked_origins
                .iter()
                .enumerate()
                .map(|(idx, rule)| {
                    let rule_remove = rule.clone();
                    div()
                        .w_full()
                        .px(px(pal.scaled_px(10.0)))
                        .py(px(pal.scaled_px(6.0)))
                        .rounded(px(pal.scaled_px(7.0)))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(pal.scaled_px(8.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(pal.scaled_px(12.0)))
                                .text_color(ob.text_primary())
                                .child(rule.clone()),
                        )
                        .child(pill_button(
                            SharedString::from(format!("settings-browser-block-rm-{idx}")),
                            tr_str(&lang, "移除", "Remove"),
                            false,
                            true,
                            false,
                            pal,
                            move |this: &mut Self, _| {
                                this.remove_blocklist_rule(&rule_remove);
                            },
                            cx,
                        ))
                        .into_any_element()
                })
                .collect()
        };

        let blocklist_row = div()
            .w_full()
            .px(px(pal.scaled_px(16.0)))
            .py(px(pal.scaled_px(12.0)))
            .flex()
            .flex_col()
            .gap(px(pal.scaled_px(8.0)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(13.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tr_str(&lang, "域名黑名单", "Blocked domains")),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                &lang,
                                "永久禁止 Fabushi 浏览器子代理访问的域名（优先级永远高于白名单与本次会话允许）。",
                                "Domains permanently blocked for the Fabushi browser subagent (always overrides allowlist).",
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(pal.scaled_px(6.0)))
                    .child(render_policy_input(
                        "settings-browser-blocklist-input",
                        SettingsBrowserInputField::Blocklist,
                        &self.blocklist_draft,
                        tr_str(
                            &lang,
                            "添加黑名单，例如 tracker.example 或 *.ads.example",
                            "Add blocked domain, e.g. tracker.example or *.ads.example",
                        ),
                        self.active_input == SettingsBrowserInputField::Blocklist,
                        self.ime_preedit.as_deref(),
                        cx,
                    ))
                    .child(pill_button(
                        "settings-browser-blocklist-add",
                        tr_str(&lang, "添加", "Add"),
                        false,
                        true,
                        false,
                        pal,
                        |this: &mut Self, _| {
                            let _ = this.submit_blocklist_draft();
                        },
                        cx,
                    )),
            )
            .when_some(self.blocklist_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.danger())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(pal.scaled_px(6.0)))
                    .children(blocklist_items),
            )
            .into_any_element();

        let subagent_policy_section = settings_section_block(
            tr_str(
                &lang,
                "AI 浏览器子代理与域名策略",
                "AI Browser Subagent & Domain Policy",
            ),
            Some(tr_str(
                &lang,
                "配置 Fabushi 浏览器子代理的模型分层、本机回环开发模式以及域名访问白名单与黑名单。",
                "Configure the Fabushi browser subagent model, localhost dev mode, and domain allowlist/blocklist.",
            )),
            pal,
            settings_group_card(
                pal,
                vec![
                    subagent_model_row,
                    settings_toggle_row(
                        IconName::Lock,
                        tr_str(
                            &lang,
                            "本机回环开发模式（localhost）",
                            "Localhost loopback development mode",
                        ),
                        Some(tr_str(
                            &lang,
                            "开启后允许在首次确认后访问 localhost / 127.0.0.1 / [::1]；仍严格禁止非回环私网（RFC 1918）与云元数据（IMDS）。",
                            "Allows first-visit approval for localhost / 127.0.0.1 / [::1] dev servers; private networks and cloud IMDS remain strictly blocked.",
                        )),
                        self.prefs.agent_allow_loopback_dev,
                        pal,
                        |this| {
                            this.toggle_loopback_dev();
                        },
                        cx,
                    ),
                    allowlist_row,
                    blocklist_row,
                ],
            ),
        );

        let sync_st = &self.snapshot.sync_status;
        let sync_enabled = self.prefs.sync.sync_enabled;
        let (sync_badge_text, sync_badge_color) = if !sync_st.authenticated {
            (
                tr_str(&lang, "未登录账号", "Not signed in").to_string(),
                ob.text_muted(),
            )
        } else if sync_st.syncing {
            (
                tr_str(&lang, "正在同步…", "Syncing…").to_string(),
                ob.accent(),
            )
        } else if sync_st.vault_locked_needs_action {
            (
                tr_str(&lang, "等待解锁或设备批准", "Unlock required").to_string(),
                ob.warning(),
            )
        } else if !sync_enabled {
            (
                tr_str(&lang, "同步已暂停", "Sync paused").to_string(),
                ob.text_muted(),
            )
        } else if sync_st.vault_unlocked {
            (
                tr_str(&lang, "已开启自动云同步", "Auto-sync active").to_string(),
                ob.success(),
            )
        } else {
            (
                tr_str(&lang, "正在初始化同步…", "Initializing…").to_string(),
                ob.accent(),
            )
        };

        let sync_mode_desc = if !sync_st.authenticated {
            tr_str(
                &lang,
                "登录 Fabushi 账号后，登录态、已保存密码、历史记录、书签、标签页与站点设置将像 Chrome 一样自动加密同步到所有设备。",
                "Sign in to your Fabushi account to automatically sync website logins, passwords, history, bookmarks, open tabs, and settings across devices like Chrome.",
            )
            .to_string()
        } else {
            let acct = sync_st
                .account_label
                .as_deref()
                .unwrap_or("Fabushi");
            let mode = match sync_st.encryption_mode.as_deref() {
                Some("account_key_v1") => {
                    tr_str(&lang, "跨设备登录即自动恢复", "Auto-restore on sign-in")
                }
                Some("split_key_v2") => {
                    tr_str(&lang, "零知识加密 · 密码登录自动恢复", "Zero-Knowledge · Auto-restore")
                }
                Some("device_keychain_v2") => {
                    tr_str(&lang, "设备钥匙串保护", "Device keychain protected")
                }
                _ => tr_str(&lang, "加密账号云同步", "Encrypted account sync"),
            };
            let last_part = sync_st
                .last_sync_label
                .as_deref()
                .map(|t| {
                    if is_zh {
                        format!(" · 上次同步 {t}")
                    } else {
                        format!(" · Last synced {t}")
                    }
                })
                .unwrap_or_default();
            format!("{acct} · {mode}{last_part}")
        };

        let sync_counts_line = if is_zh {
            format!(
                "登录态 {} 条 · 密码 {} 条 · 历史 {} 条 · 书签 {} 条 · 标签页 {} 个 · 权限 {} 条 · 指纹环境 {} 个（{} 条登录态）",
                sync_st.cookies_count,
                sync_st.passwords_count,
                sync_st.history_count,
                sync_st.bookmarks_count,
                sync_st.open_tabs_count,
                sync_st.permissions_count,
                sync_st.fingerprint_profiles_count,
                sync_st.fingerprint_cookies_count
            )
        } else {
            format!(
                "{} cookies · {} logins · {} history · {} bookmarks · {} tabs · {} permissions · {} profiles ({} profile cookies)",
                sync_st.cookies_count,
                sync_st.passwords_count,
                sync_st.history_count,
                sync_st.bookmarks_count,
                sync_st.open_tabs_count,
                sync_st.permissions_count,
                sync_st.fingerprint_profiles_count,
                sync_st.fingerprint_cookies_count
            )
        };
        let temp_profile_warning = diag.filter(|d| d.profile_temporary).map(|d| {
            let reason = d
                .profile_fallback_reason
                .as_deref()
                .unwrap_or("profile_lock_or_key_fallback");
            if is_zh {
                format!(
                    "注意：当前浏览器引擎回退到了临时本地配置目录（原因：{reason}）。重启浏览器引擎可恢复持久化存储，同时账号云同步正在持续保护您的网站登录态。"
                )
            } else {
                format!(
                    "Notice: Browser engine fell back to a temporary local profile ({reason}). Restart the engine to restore lasting disk storage; cloud sync is preserving your logins."
                )
            }
        });

        let mut sync_actions_row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));

        if !sync_st.authenticated {
            sync_actions_row = sync_actions_row.child(pill_button(
                "settings-browser-sync-login-btn",
                tr_str(&lang, "登录账号开启同步", "Sign In to Sync"),
                true,
                false,
                false,
                pal,
                |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::OpenLoginForSync);
                },
                cx,
            ));
        } else if sync_st.vault_locked_needs_action {
            sync_actions_row = sync_actions_row.child(pill_button(
                "settings-browser-sync-unlock-btn",
                tr_str(&lang, "前往隐私与安全解锁", "Unlock in Privacy & Security"),
                true,
                false,
                false,
                pal,
                |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::OpenPrivacyVaultSettings);
                },
                cx,
            ));
        } else {
            sync_actions_row = sync_actions_row.child(pill_button(
                "settings-browser-sync-now-btn",
                if sync_st.syncing {
                    tr_str(&lang, "正在同步…", "Syncing…")
                } else {
                    tr_str(&lang, "立即同步", "Sync Now")
                },
                true,
                false,
                sync_st.syncing || !sync_enabled || !sync_st.vault_unlocked,
                pal,
                |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::SyncBrowserNow);
                },
                cx,
            ));
            if sync_st.can_upgrade_to_account_auto_sync {
                sync_actions_row = sync_actions_row.child(pill_button(
                    "settings-browser-sync-upgrade-btn",
                    tr_str(
                        &lang,
                        "升级为新设备登录即自动恢复",
                        "Enable Auto-Restore on New Devices",
                    ),
                    false,
                    false,
                    sync_st.syncing,
                    pal,
                    |this: &mut Self, _| {
                        this.emit_event(SettingsBrowserEvent::EnableAccountAutoSync);
                    },
                    cx,
                ));
            }
            sync_actions_row = sync_actions_row.child(pill_button(
                "settings-browser-sync-vault-btn",
                tr_str(&lang, "管理保管库与密码", "Manage Vault & Passwords"),
                false,
                false,
                false,
                pal,
                |this: &mut Self, _| {
                    this.emit_event(SettingsBrowserEvent::OpenPrivacyVaultSettings);
                },
                cx,
            ));
        }

        let sync_header_row = div()
            .w_full()
            .px(px(14.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(tg_icon_rgba(IconName::Lock, 15.0, ob.accent()))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        &lang,
                                        "Fabushi 账号浏览器同步",
                                        "Fabushi Account Browser Sync",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(rgba(((sync_badge_color.r * 255.0) as u32) << 24
                                | ((sync_badge_color.g * 255.0) as u32) << 16
                                | ((sync_badge_color.b * 255.0) as u32) << 8
                                | 0x26))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(sync_badge_color)
                            .child(sync_badge_text),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(sync_mode_desc),
            )
            .when(sync_st.authenticated, |col| {
                col.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(sync_counts_line),
                )
            })
            .when_some(temp_profile_warning, |col, warn| {
                col.child(
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(rgba(
                            ((ob.warning().r * 255.0) as u32) << 24
                                | ((ob.warning().g * 255.0) as u32) << 16
                                | ((ob.warning().b * 255.0) as u32) << 8
                                | 0x22,
                        ))
                        .text_size(px(11.5))
                        .text_color(ob.warning())
                        .child(warn),
                )
            })
            .when_some(sync_st.last_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.danger())
                        .child(err),
                )
            })
            .child(sync_actions_row)
            .into_any_element();

        let mut sync_card_rows: Vec<AnyElement> = vec![
            sync_header_row,
            settings_toggle_row(
                IconName::Lock,
                tr_str(&lang, "自动同步浏览器数据", "Auto-sync browser data"),
                Some(tr_str(
                    &lang,
                    "开启后，登录同一 Fabushi 账号时自动恢复并持续同步已勾选的浏览器数据。",
                    "Automatically restore and continuously sync selected browser data when signed into your Fabushi account.",
                )),
                self.prefs.sync.sync_enabled,
                pal,
                |this| {
                    this.prefs.sync.sync_enabled = !this.prefs.sync.sync_enabled;
                    this.emit_prefs_changed();
                },
                cx,
            ),
        ];

        if self.prefs.sync.sync_enabled {
            sync_card_rows.push(settings_toggle_row(
                IconName::CommunityGlobe,
                tr_str(&lang, "网站登录状态（Cookie 与本地存储）", "Website Sign-ins (Cookies & LocalStorage)"),
                Some(tr_str(
                    &lang,
                    "跨设备保持已登录的网站会话，切换设备后免重新登录。",
                    "Keep active website login sessions synced across macOS, Windows, and Linux.",
                )),
                self.prefs.sync.sync_sessions_and_cookies,
                pal,
                |this| {
                    this.prefs.sync.sync_sessions_and_cookies =
                        !this.prefs.sync.sync_sessions_and_cookies;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::BotRobot,
                tr_str(
                    &lang,
                    "指纹浏览器环境与多账号登录态",
                    "Fingerprint Profiles & Multi-Account Logins",
                ),
                Some(tr_str(
                    &lang,
                    "端到端加密同步所有指纹环境配置、代理凭据及每个环境隔离的网站 Cookie 与本地存储。",
                    "End-to-end encrypted sync of all fingerprint profiles, proxy credentials, and each profile's isolated cookies & localStorage.",
                )),
                self.prefs.sync.sync_fingerprint_profiles,
                pal,
                |this| {
                    this.prefs.sync.sync_fingerprint_profiles =
                        !this.prefs.sync.sync_fingerprint_profiles;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::Lock,
                tr_str(&lang, "已保存的账号密码与两步验证", "Saved Passwords & TOTP"),
                Some(tr_str(
                    &lang,
                    "加密同步网站账号密码并在地址栏提供一键自动填充。",
                    "Encrypt and sync website credentials with one-click address bar autofill.",
                )),
                self.prefs.sync.sync_passwords,
                pal,
                |this| {
                    this.prefs.sync.sync_passwords = !this.prefs.sync.sync_passwords;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::ClockSending,
                tr_str(&lang, "浏览历史记录", "Browsing History"),
                Some(tr_str(
                    &lang,
                    "同步访问过的网页记录、地址栏自动补全与清除操作。",
                    "Sync visited pages, omnibox suggestions, and clear-history actions.",
                )),
                self.prefs.sync.sync_history,
                pal,
                |this| {
                    this.prefs.sync.sync_history = !this.prefs.sync.sync_history;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::FileDoc,
                tr_str(&lang, "书签", "Bookmarks"),
                Some(tr_str(
                    &lang,
                    "同步收藏的网页书签，在新标签页与书签菜单中实时可用。",
                    "Sync bookmarked pages across the New Tab page and Bookmarks menu.",
                )),
                self.prefs.sync.sync_bookmarks,
                pal,
                |this| {
                    this.prefs.sync.sync_bookmarks = !this.prefs.sync.sync_bookmarks;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::CommunityGlobe,
                tr_str(&lang, "已打开与最近关闭的标签页", "Open & Recently Closed Tabs"),
                Some(tr_str(
                    &lang,
                    "在新设备登录时自动恢复之前正在浏览的标签页。",
                    "Restore your open browsing tabs automatically when signing in on a fresh device.",
                )),
                self.prefs.sync.sync_open_tabs,
                pal,
                |this| {
                    this.prefs.sync.sync_open_tabs = !this.prefs.sync.sync_open_tabs;
                    this.emit_prefs_changed();
                },
                cx,
            ));
            sync_card_rows.push(settings_toggle_row(
                IconName::BotRobot,
                tr_str(&lang, "站点权限、缩放比例与浏览器偏好", "Site Permissions, Zoom & Preferences"),
                Some(tr_str(
                    &lang,
                    "同步网站权限、单站点缩放比例、默认搜索引擎与 AI 域名白名单。",
                    "Sync per-site permissions, zoom levels, default search engine, and AI origin rules.",
                )),
                self.prefs.sync.sync_settings,
                pal,
                |this| {
                    this.prefs.sync.sync_settings = !this.prefs.sync.sync_settings;
                    this.emit_prefs_changed();
                },
                cx,
            ));
        }

        settings_container(pal)
            .when_some(notice_banner, |col, banner| col.child(banner))
            .child(settings_section_block(
                tr_str(&lang, "账号浏览器同步", "Account Browser Sync"),
                Some(tr_str(
                    &lang,
                    "像 Chrome 一样，登录 Fabushi 账号即可在各设备自动同步并恢复默认浏览器与指纹浏览器的登录态、密码、历史记录、书签与标签页。",
                    "Automatically sync and restore default & fingerprint browser sessions, passwords, history, bookmarks, and tabs across devices when signed in.",
                )),
                pal,
                settings_group_card(pal, sync_card_rows),
            ))
            .child(self.render_session_keepalive_section(cx))
            .child(settings_section_block(
                tr_str(&lang, "内置浏览器引擎", "Built-in Browser Engine"),
                Some(tr_str(
                    &lang,
                    "管理独立 CEF 156 浏览器引擎的安装、重启、修复与后台预加载。",
                    "Manage installation, restart, repair, and background preloading for the standalone CEF 156 engine.",
                )),
                pal,
                settings_group_card(
                    pal,
                    vec![
                        engine_header_row,
                        settings_toggle_row(
                            IconName::ClockSending,
                            tr_str(
                                &lang,
                                "后台自动预下载并预热引擎",
                                "Preload browser engine in background",
                            ),
                            Some(tr_str(
                                &lang,
                                "空闲时在后台静默下载并预热依赖，首次打开网页无需长时间等待。",
                                "Quietly download and warm the engine in the background so the first page opens fast.",
                            )),
                            self.prefs.background_prefetch_engine,
                            pal,
                            |this| {
                                this.prefs.background_prefetch_engine =
                                    !this.prefs.background_prefetch_engine;
                                this.emit_prefs_changed();
                            },
                            cx,
                        ),
                    ],
                ),
            ))
            .child(settings_section_block(
                tr_str(&lang, "浏览行为", "Browsing"),
                None,
                pal,
                settings_group_card(
                    pal,
                    vec![
                        settings_toggle_row(
                            IconName::CommunityGlobe,
                            tr_str(&lang, "在 Fabushi 中打开链接", "Open links in Fabushi"),
                            Some(tr_str(
                                &lang,
                                "点击聊天中的网页链接时使用内置浏览器打开；按住 Shift 点击可使用系统默认浏览器。",
                                "Open clicked web links in the built-in browser. Hold Shift and click to use your default browser.",
                            )),
                            self.prefs.open_links_in_builtin_browser,
                            pal,
                            |this| {
                                this.prefs.open_links_in_builtin_browser =
                                    !this.prefs.open_links_in_builtin_browser;
                                this.emit_prefs_changed();
                            },
                            cx,
                        ),
                        settings_toggle_row(
                            IconName::BotRobot,
                            tr_str(
                                &lang,
                                "AI 打开网页时自动切到浏览器",
                                "Open browser automatically when agent opens a page",
                            ),
                            Some(tr_str(
                                &lang,
                                "当 AI 助手浏览网页或需要人工接管登录时自动展示内置浏览器。",
                                "Automatically bring up the built-in browser when an AI agent navigates or needs human sign-in.",
                            )),
                            self.prefs.auto_open_agent_pages,
                            pal,
                            |this| {
                                this.prefs.auto_open_agent_pages =
                                    !this.prefs.auto_open_agent_pages;
                                this.emit_prefs_changed();
                            },
                            cx,
                        ),
                        settings_static_row(
                            tr_str(&lang, "默认搜索引擎", "Default search engine"),
                            Some(tr_str(
                                &lang,
                                "在内置浏览器地址栏直接输入关键词搜索时使用的引擎。",
                                "Used when typing search queries directly into the built-in browser address bar.",
                            )),
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(pal.scaled_px(6.0)))
                                .children(search_engine_pills),
                            pal,
                        ),
                    ],
                ),
            ))
            .child(self.render_fingerprint_profiles_section(cx))
            .child(subagent_policy_section)
            .child(self.render_chrome_extension_section(cx))
            .child(settings_section_block(
                tr_str(&lang, "从其他浏览器导入", "Import from another browser"),
                Some(tr_str(
                    &lang,
                    "通过临时快照只读导入，不会修改或锁定正在运行的外部浏览器。",
                    "Reads from temporary snapshots without modifying or locking your running browsers.",
                )),
                pal,
                settings_group_card(pal, import_rows),
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(advanced_card)
                    .when_some(advanced_body, |col, body| col.child(body)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn browser_settings_defaults_and_sync_work() {
        let mut view = SettingsBrowserSections::new();
        assert!(view.prefs.open_links_in_builtin_browser);
        assert!(view.prefs.auto_open_agent_pages);
        assert!(view.prefs.background_prefetch_engine);
        assert!(!view.prefs.share_signins_with_remote);
        assert_eq!(view.prefs.default_search_engine, "google");
        assert!(!view.advanced_expanded);
        assert!(view.take_event().is_none());

        let custom = BrowserPreferences {
            open_links_in_builtin_browser: false,
            auto_open_agent_pages: false,
            background_prefetch_engine: true,
            share_signins_with_remote: true,
            default_search_engine: "baidu".to_string(),
            ..Default::default()
        };
        view.sync_preferences(&custom);
        assert_eq!(view.prefs, custom);

        view.emit_event(SettingsBrowserEvent::ReinstallEngine);
        assert!(matches!(
            view.take_event(),
            Some(SettingsBrowserEvent::ReinstallEngine)
        ));
        assert!(view.take_event().is_none());
    }

    #[std::prelude::v1::test]
    fn extension_snapshot_and_sign_in_events_roundtrip() {
        let mut view = SettingsBrowserSections::new();
        let snap = BrowserSettingsSnapshot {
            extension: DesktopExtensionSnapshot {
                running: true,
                port: Some(43123),
                ws_url: Some("ws://127.0.0.1:43123/v1/fabushi/ext".to_string()),
                native_messaging_host_name: "com.fabushi.extension_host".to_string(),
                connected: true,
                connected_extension_id: Some("abcdefghijklmnop".to_string()),
                connected_extension_version: Some("1.0.0".to_string()),
                connected_sessions: 1,
                pending_sign_in_requests: vec![PendingExtensionSignInRow {
                    id: "req-1".to_string(),
                    choices: [14, 42, 87],
                    platform: Some("macOS Chrome".to_string()),
                    created_at: "2026-12-06T00:00:00Z".to_string(),
                    expires_at: "2026-12-06T00:05:00Z".to_string(),
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        view.sync_snapshot(snap);
        assert!(view.snapshot.extension.connected);
        assert_eq!(view.snapshot.extension.pending_sign_in_requests.len(), 1);
        assert_eq!(
            view.snapshot.extension.pending_sign_in_requests[0].choices,
            [14, 42, 87]
        );

        view.emit_event(SettingsBrowserEvent::AnswerExtensionSignIn {
            request_id: "req-1".to_string(),
            number: 42,
        });
        assert!(matches!(
            view.take_event(),
            Some(SettingsBrowserEvent::AnswerExtensionSignIn {
                request_id,
                number: 42
            }) if request_id == "req-1"
        ));
    }

    #[std::prelude::v1::test]
    fn format_bytes_human_scales_cleanly() {
        assert_eq!(format_bytes_human(0), "0 MB");
        assert_eq!(format_bytes_human(5_400_000), "5.4 MB");
        assert_eq!(format_bytes_human(184_000_000), "184 MB");
        assert_eq!(format_bytes_human(1_250_000_000), "1.25 GB");
    }
}
