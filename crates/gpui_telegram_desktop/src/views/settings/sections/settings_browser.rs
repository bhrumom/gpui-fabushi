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

/// Live browser snapshot pushed from `AppShell` into `SettingsBrowserSections`.
#[derive(Clone, Debug, Default)]
pub struct BrowserSettingsSnapshot {
    pub diagnostics: Option<EngineDiagnosticsSnapshot>,
    pub detected_browsers: Vec<DetectedBrowserSource>,
    pub site_permissions: Vec<SiteDecision>,
    pub cookie_count: Option<usize>,
    pub status_notice: Option<(bool, String)>,
    pub busy_label: Option<String>,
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

        let (status_badge_text, status_badge_color, failure_detail) = match &status {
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

        let engine_subtitle = if matches!(status, EngineStatus::Ready) {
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
                                                    .child(tr_str(
                                                        &lang,
                                                        "Fabushi Chromium 引擎",
                                                        "Fabushi Chromium Engine",
                                                    )),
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

        settings_container(pal)
            .when_some(notice_banner, |col, banner| col.child(banner))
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
    fn format_bytes_human_scales_cleanly() {
        assert_eq!(format_bytes_human(0), "0 MB");
        assert_eq!(format_bytes_human(5_400_000), "5.4 MB");
        assert_eq!(format_bytes_human(184_000_000), "184 MB");
        assert_eq!(format_bytes_human(1_250_000_000), "1.25 GB");
    }
}
