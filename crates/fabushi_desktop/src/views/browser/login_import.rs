//! One-Click Local Browser Login Migration Entry & Popover (`导入本机浏览器登录态`).
//!
//! Invokes `bot_browser::session_import` (`probe_local_chrome_cookies` and
//! `import_cookies_from_chrome_sqlite`) alongside `bot_browser::engine::discover_external_browsers`
//! to discover Chrome / Edge / Brave / Arc profiles locally, import decrypted cookies strictly
//! on-device (zero cloud upload), and show transparent status & macOS Keychain/TCC guidance.

use std::path::PathBuf;
use std::sync::Arc;

use bot_browser::engine::{
    discover_external_browsers, DetectedBrowserSource, ExternalBrowserEngine, WireCookie,
};
use bot_browser::{
    import_browser_profile_full, probe_local_chrome_cookies, BotBrowserError, BrowserCookie,
    BrowserProfileStore, ChromeImportOptions, ChromeImportProbe, SystemChromeKeyProvider,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::TdesktopThemePalette;
use crate::views::browser::openbot_browser_chrome::{openbot_browser_icon, OpenBotBrowserIcon};
use crate::views::browser::recorder_panel::ChromeProbeUiState;
use crate::views::browser::workspace::{
    resolve_browser_tokio_handle, run_on_tokio, BrowserWorkspace,
};
use crate::views::browser::BrowserEngineKind;

/// Single discovered local Chromium-family or Firefox profile selectable for 1-click login import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBrowserProfileOption {
    pub browser_id: String,
    pub browser_name: String,
    pub profile_name: String,
    pub engine: ExternalBrowserEngine,
    pub profile_dir: PathBuf,
    pub cookies_db_path: PathBuf,
}

/// Transparent status feedback for the local browser login migration popover.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LoginImportFeedback {
    #[default]
    Idle,
    Probing,
    Importing {
        browser_name: String,
        profile_name: String,
    },
    Imported {
        browser_name: String,
        profile_name: String,
        imported_count: usize,
        skipped_encrypted: usize,
        skipped_expired: usize,
        local_storage_origins_count: usize,
        local_storage_entries_count: usize,
        skipped_app_bound_v20: usize,
        diagnostic_guidance: Option<String>,
    },
    PermissionDeniedTcc {
        path: String,
        guidance: String,
    },
    NotFound,
    Error(String),
}

/// Pure-logic state for the toolbar/empty-state local login import popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginImportPopoverState {
    pub open: bool,
    pub detected_profiles: Vec<LocalBrowserProfileOption>,
    pub default_chrome_probe: ChromeProbeUiState,
    pub feedback: LoginImportFeedback,
}

impl Default for LoginImportPopoverState {
    fn default() -> Self {
        Self {
            open: false,
            detected_profiles: Vec::new(),
            default_chrome_probe: ChromeProbeUiState::NotProbed,
            feedback: LoginImportFeedback::Idle,
        }
    }
}

impl LoginImportPopoverState {
    pub fn apply_probe_results(
        &mut self,
        sources: &[DetectedBrowserSource],
        chrome_probe: ChromeImportProbe,
    ) {
        self.detected_profiles = collect_importable_profiles(sources);
        let probe_ui = ChromeProbeUiState::from(chrome_probe);
        match &probe_ui {
            ChromeProbeUiState::PermissionDeniedTcc { path, guidance }
                if self.detected_profiles.is_empty() =>
            {
                self.feedback = LoginImportFeedback::PermissionDeniedTcc {
                    path: path.clone(),
                    guidance: guidance.clone(),
                };
            }
            ChromeProbeUiState::NotFound if self.detected_profiles.is_empty() => {
                self.feedback = LoginImportFeedback::NotFound;
            }
            _ => {
                if matches!(self.feedback, LoginImportFeedback::Probing) {
                    self.feedback = LoginImportFeedback::Idle;
                }
            }
        }
        self.default_chrome_probe = probe_ui;
    }
}

fn browser_priority_rank(browser_id: &str) -> u8 {
    match browser_id.trim().to_ascii_lowercase().as_str() {
        "chrome" => 0,
        "arc" => 1,
        "edge" => 2,
        "brave" => 3,
        "chromium" => 4,
        "vivaldi" => 5,
        "firefox" | "zen" => 6,
        _ => 7,
    }
}

/// Filters discovered external browser sources down to Chromium-family and Firefox profiles with
/// a readable cookies SQLite path, ordered with Chrome / Arc / Edge / Brave / Chromium / Firefox.
pub fn collect_importable_profiles(
    sources: &[DetectedBrowserSource],
) -> Vec<LocalBrowserProfileOption> {
    let mut out = Vec::new();
    for source in sources {
        if !matches!(
            source.engine,
            ExternalBrowserEngine::Chromium | ExternalBrowserEngine::Firefox
        ) {
            continue;
        }
        for profile in &source.profiles {
            let Some(ref cookies_path) = profile.cookies_db else {
                continue;
            };
            out.push(LocalBrowserProfileOption {
                browser_id: source.id.clone(),
                browser_name: source.name.clone(),
                profile_name: profile.name.clone(),
                engine: source.engine,
                profile_dir: profile.directory.clone(),
                cookies_db_path: cookies_path.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        browser_priority_rank(&a.browser_id)
            .cmp(&browser_priority_rank(&b.browser_id))
            .then_with(|| a.browser_name.cmp(&b.browser_name))
            .then_with(|| a.profile_name.cmp(&b.profile_name))
    });
    out
}

/// Formats localized macOS Keychain / Full Disk Access TCC guidance with zero-cloud-upload clarity.
pub fn format_tcc_keychain_guidance(raw_guidance: &str, is_zh: bool) -> String {
    let detail = raw_guidance.trim();
    if is_zh {
        if detail.is_empty() {
            "系统拦截了对本机浏览器 Cookie 或 macOS 钥匙串（Safe Storage）的读取。请在「系统设置 → 隐私与安全性 → 完全磁盘访问权限」授权 Fabushi，并在钥匙串弹窗中选择「允许」后重试（所有 Cookie 仅在本机解密写入，零云端上传）。".to_string()
        } else {
            format!(
                "需要本机权限授权：{detail}。如在 macOS 上触发钥匙串「Safe Storage」弹窗，请选择「允许」或「始终允许」（全程仅本机处理，零云端上传）。"
            )
        }
    } else if detail.is_empty() {
        "Local access to the browser Cookies DB or macOS Keychain (Safe Storage) was denied. Grant Full Disk Access to Fabushi in System Settings → Privacy & Security and click Allow on the Keychain prompt (100% local-only, zero cloud upload).".to_string()
    } else {
        format!(
            "Local permission required: {detail}. On macOS, click Allow on the Keychain \"Safe Storage\" prompt and retry (100% local-only, zero cloud upload)."
        )
    }
}

/// Formats transparent status feedback `(is_warning_or_error, message)` for the import popover.
pub fn format_login_import_feedback(
    feedback: &LoginImportFeedback,
    is_zh: bool,
) -> Option<(bool, String)> {
    match feedback {
        LoginImportFeedback::Idle => None,
        LoginImportFeedback::Probing => Some((
            false,
            if is_zh {
                "正在扫描本机 Chrome / Arc / Edge / Brave / Firefox 配置…".to_string()
            } else {
                "Scanning local Chrome / Arc / Edge / Brave / Firefox profiles…".to_string()
            },
        )),
        LoginImportFeedback::Importing {
            browser_name,
            profile_name,
        } => Some((
            false,
            if is_zh {
                format!("正在本机导入 {browser_name}（{profile_name}）登录态与 LocalStorage…")
            } else {
                format!("Importing local logins & LocalStorage from {browser_name} ({profile_name})…")
            },
        )),
        LoginImportFeedback::Imported {
            browser_name,
            profile_name,
            imported_count,
            skipped_encrypted,
            skipped_expired,
            local_storage_origins_count,
            local_storage_entries_count,
            skipped_app_bound_v20,
            diagnostic_guidance,
        } => {
            if *imported_count == 0
                && *local_storage_entries_count == 0
                && (*skipped_encrypted > 0 || *skipped_app_bound_v20 > 0)
            {
                if *skipped_app_bound_v20 > 0 {
                    let extra = diagnostic_guidance
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| format!("（{s}）"))
                        .unwrap_or_default();
                    let guidance = if is_zh {
                        format!(
                            "{browser_name}（{profile_name}）中有 {skipped_app_bound_v20} 条 Cookie 启用了 Windows Chrome 127+ App-Bound（v20）应用绑定加密，第三方程序无法离线解密{extra}。建议安装并连接「Fabushi Chrome 扩展」直接复用登录态，或在内置浏览器中手动登录一次（仅本机保存，零云端上传）。"
                        )
                    } else {
                        format!(
                            "Skipped {skipped_app_bound_v20} Windows Chrome 127+ App-Bound (v20) encrypted cookie(s) in {browser_name} ({profile_name}){extra}. Connect the Fabushi Chrome Extension to share live sessions or sign in once inside Fabushi (local-only, zero cloud upload)."
                        )
                    };
                    return Some((true, guidance));
                }
                let guidance = if is_zh {
                    format!(
                        "从 {browser_name}（{profile_name}）读取到 {skipped_encrypted} 条加密 Cookie，但未能获取系统钥匙串解密密钥。请在 macOS 钥匙串弹窗允许 Fabushi 读取 Safe Storage 密钥后重试（仅本机解密，零云端上传）。"
                    )
                } else {
                    format!(
                        "Found {skipped_encrypted} encrypted cookie(s) in {browser_name} ({profile_name}), but OS Keychain decryption was denied or unavailable. Allow Fabushi in macOS Keychain Safe Storage and retry (local-only, zero cloud upload)."
                    )
                };
                return Some((true, guidance));
            }
            let msg = if is_zh {
                let mut base = format!(
                    "已从 {browser_name}（{profile_name}）导入 {imported_count} 条登录 Cookie"
                );
                if *local_storage_entries_count > 0 {
                    base.push_str(&format!(
                        " 及 {local_storage_origins_count} 个站点的 {local_storage_entries_count} 条 LocalStorage"
                    ));
                }
                base.push_str("（仅本机保存 · 零云端上传）");
                if *skipped_app_bound_v20 > 0 {
                    base.push_str(&format!(
                        "；另有 {skipped_app_bound_v20} 条 Windows App-Bound (v20) 加密 Cookie 已跳过（可用 Fabushi Chrome 扩展复用）"
                    ));
                }
                if *skipped_encrypted > 0 || *skipped_expired > 0 {
                    base.push_str(&format!(
                        "；已跳过 {skipped_encrypted} 条不可解密 / {skipped_expired} 条已过期"
                    ));
                }
                base
            } else {
                let mut base = format!(
                    "Imported {imported_count} login cookie(s)"
                );
                if *local_storage_entries_count > 0 {
                    base.push_str(&format!(
                        " and {local_storage_entries_count} LocalStorage item(s) across {local_storage_origins_count} origin(s)"
                    ));
                }
                base.push_str(&format!(
                    " from {browser_name} ({profile_name}) — local-only, zero cloud upload"
                ));
                if *skipped_app_bound_v20 > 0 {
                    base.push_str(&format!(
                        " (skipped {skipped_app_bound_v20} Windows App-Bound v20 cookie(s); use Fabushi Chrome Extension for live sharing)"
                    ));
                }
                if *skipped_encrypted > 0 || *skipped_expired > 0 {
                    base.push_str(&format!(
                        " (skipped {skipped_encrypted} encrypted / {skipped_expired} expired)"
                    ));
                }
                base
            };
            Some((*skipped_app_bound_v20 > 0 && *imported_count == 0, msg))
        }
        LoginImportFeedback::PermissionDeniedTcc { guidance, .. } => {
            Some((true, format_tcc_keychain_guidance(guidance, is_zh)))
        }
        LoginImportFeedback::NotFound => Some((
            true,
            if is_zh {
                "未检测到本机 Chrome / Arc / Edge / Brave / Firefox Cookie 数据库。请确认浏览器已安装并登录过网站。".to_string()
            } else {
                "No local Chrome / Arc / Edge / Brave / Firefox cookie database was detected.".to_string()
            },
        )),
        LoginImportFeedback::Error(err) => Some((
            true,
            if is_zh {
                format!("本机登录态导入失败：{err}")
            } else {
                format!("Local login import failed: {err}")
            },
        )),
    }
}

fn browser_cookies_to_wire(cookies: &[BrowserCookie]) -> Vec<WireCookie> {
    cookies
        .iter()
        .filter(|c| !bot_browser::browser_sync::is_ephemeral_login_handshake_cookie(c))
        .map(bot_browser::browser_sync::browser_cookie_to_wire_cookie)
        .collect()
}

// ============================================================================
// BrowserWorkspace One-Click Local Browser Login Migration Integration
// ============================================================================

impl BrowserWorkspace {
    /// Opens or closes the local browser login migration popover and probes Chrome/Edge/Brave/Arc.
    pub fn toggle_login_import_popover(&mut self, cx: &mut Context<Self>) {
        let next = !self.login_import.open;
        self.close_all_browser_popovers();
        self.login_import.open = next;
        if next {
            self.probe_local_browser_login_sources(cx);
        } else {
            cx.notify();
        }
    }

    /// Probes installed Chrome / Edge / Brave / Arc profiles and default Chrome cookie DB locally.
    pub fn probe_local_browser_login_sources(&mut self, cx: &mut Context<Self>) {
        self.login_import.feedback = LoginImportFeedback::Probing;
        self.login_import.default_chrome_probe = ChromeProbeUiState::Probing;
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                tokio::task::spawn_blocking(|| {
                    let sources = discover_external_browsers();
                    let chrome_probe = probe_local_chrome_cookies();
                    (sources, chrome_probe)
                })
                .await
                .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok((sources, chrome_probe))) => {
                        this.recorder.chrome_probe = ChromeProbeUiState::from(chrome_probe.clone());
                        this.login_import.apply_probe_results(&sources, chrome_probe);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.login_import.feedback = LoginImportFeedback::Error(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Imports cookies + Chromium `localStorage` locally from a discovered Chromium-family or
    /// Firefox profile, writing strictly into local Fabushi browser storage + active engine.
    pub fn import_login_cookies_from_local_profile(
        &mut self,
        browser_name: String,
        profile_name: String,
        db_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let inferred_id = db_path
            .as_deref()
            .and_then(bot_browser::infer_browser_id_from_cookie_path)
            .map(ToString::to_string)
            .unwrap_or_else(|| browser_name.trim().to_ascii_lowercase());
        let profile_dir = db_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(|p| {
                if p.file_name().and_then(|n| n.to_str()) == Some("Network") {
                    p.parent().unwrap_or(p).to_path_buf()
                } else {
                    p.to_path_buf()
                }
            });
        self.import_login_profile_full(
            inferred_id,
            browser_name,
            profile_name,
            ExternalBrowserEngine::Chromium,
            profile_dir,
            db_path,
            cx,
        );
    }

    /// Full cross-platform / cross-browser local-only login import (Chromium & Firefox cookies +
    /// Chromium `Local Storage/leveldb`, per-browser macOS Keychain / Windows DPAPI+AES-GCM /
    /// Linux Secret Service, and transparent Windows `v20` App-Bound guidance).
    #[allow(clippy::too_many_arguments)]
    pub fn import_login_profile_full(
        &mut self,
        browser_id: String,
        browser_name: String,
        profile_name: String,
        engine: ExternalBrowserEngine,
        profile_dir: Option<PathBuf>,
        db_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.login_import.feedback = LoginImportFeedback::Importing {
            browser_name: browser_name.clone(),
            profile_name: profile_name.clone(),
        };
        let cef_host = Arc::clone(&self.cef_host);
        let active_is_cef = self.active_engine == BrowserEngineKind::CefEngine;
        let active_backend = self.active_backend_arc();
        let profile_id = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.notify();

        enum LocalImportOutcome {
            Success {
                imported_count: usize,
                persisted_count: usize,
                skipped_encrypted: usize,
                skipped_expired: usize,
                local_storage_origins_count: usize,
                local_storage_entries_count: usize,
                skipped_app_bound_v20: usize,
                diagnostic_guidance: Option<String>,
            },
            PermissionDeniedTcc {
                path: String,
                guidance: String,
            },
            NotFound,
            Error(String),
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let blocking_res = tokio::task::spawn_blocking(move || {
                    let target_path = match db_path {
                        Some(p) => p,
                        None => match probe_local_chrome_cookies() {
                            ChromeImportProbe::Available { path, .. } => path,
                            ChromeImportProbe::PermissionDeniedTcc { path, guidance } => {
                                return Ok(Err(LocalImportOutcome::PermissionDeniedTcc {
                                    path: path.display().to_string(),
                                    guidance,
                                }));
                            }
                            ChromeImportProbe::NotFound => {
                                return Ok(Err(LocalImportOutcome::NotFound));
                            }
                        },
                    };
                    let effective_profile_dir = profile_dir.unwrap_or_else(|| {
                        target_path
                            .parent()
                            .map(|p| {
                                if p.file_name().and_then(|n| n.to_str()) == Some("Network") {
                                    p.parent().unwrap_or(p).to_path_buf()
                                } else {
                                    p.to_path_buf()
                                }
                            })
                            .unwrap_or_default()
                    });
                    let opts = ChromeImportOptions {
                        domain_filter: None,
                        include_expired: false,
                        skip_undecryptable: true,
                    };
                    let key_provider = SystemChromeKeyProvider::for_browser(&browser_id);
                    match import_browser_profile_full(
                        &browser_id,
                        engine,
                        &effective_profile_dir,
                        Some(&target_path),
                        &key_provider,
                        &opts,
                    ) {
                        Ok(full_report) => Ok(Ok(full_report)),
                        Err(BotBrowserError::PermissionDenied(guidance)) => {
                            Ok(Err(LocalImportOutcome::PermissionDeniedTcc {
                                path: target_path.display().to_string(),
                                guidance,
                            }))
                        }
                        Err(BotBrowserError::Keyring(msg)) => {
                            Ok(Err(LocalImportOutcome::PermissionDeniedTcc {
                                path: target_path.display().to_string(),
                                guidance: msg,
                            }))
                        }
                        Err(err) => Err(err.to_string()),
                    }
                })
                .await
                .map_err(|e| e.to_string())?;

                let full = match blocking_res {
                    Ok(Ok(full)) => full,
                    Ok(Err(outcome)) => return Ok::<LocalImportOutcome, String>(outcome),
                    Err(err) => return Ok(LocalImportOutcome::Error(err)),
                };
                let report = &full.cookies_report;
                let cleaned_cookies: Vec<BrowserCookie> = {
                    let mut list: Vec<BrowserCookie> = report
                        .cookies
                        .iter()
                        .filter(|c| !bot_browser::browser_sync::is_ephemeral_login_handshake_cookie(c))
                        .cloned()
                        .map(|mut c| {
                            bot_browser::browser_sync::normalize_cookie_scope(&mut c);
                            c
                        })
                        .collect();
                    list = bot_browser::browser_sync::deduplicate_shadowing_cookies(list);
                    list
                };

                let mut imported_count = cleaned_cookies.len();
                if active_is_cef && !cleaned_cookies.is_empty() {
                    let wire = browser_cookies_to_wire(&cleaned_cookies);
                    if let Ok(cef_imported) = cef_host.import_profile_cookies_async(wire).await {
                        imported_count = cef_imported as usize;
                    }
                } else if let Some(ref backend) = active_backend {
                    if !cleaned_cookies.is_empty() {
                        if let Ok(n) = backend.import_cookies(&cleaned_cookies).await {
                            imported_count = n;
                        }
                    }
                }

                if !full.local_storage.is_empty() {
                    if let Some(ref backend) = active_backend {
                        let _ = backend.import_local_storage(&full.local_storage).await;
                    }
                }

                let store = BrowserProfileStore::new(&data_dir);
                let persisted_count = if !cleaned_cookies.is_empty() {
                    store
                        .merge_cookies(&profile_id, None, &cleaned_cookies)
                        .unwrap_or(imported_count)
                } else {
                    0
                };
                if !full.local_storage.is_empty() {
                    let _ = store.save_local_storage(&profile_id, None, &full.local_storage);
                }

                Ok(LocalImportOutcome::Success {
                    imported_count,
                    persisted_count,
                    skipped_encrypted: report.skipped_encrypted_count,
                    skipped_expired: report.skipped_expired_count,
                    local_storage_origins_count: full.local_storage_origins_count,
                    local_storage_entries_count: full.local_storage_entries_count,
                    skipped_app_bound_v20: report.skipped_app_bound_v20_count,
                    diagnostic_guidance: report.diagnostic_guidance.clone(),
                })
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                let is_zh = this.language_id.starts_with("zh");
                match res {
                    Ok(Ok(LocalImportOutcome::Success {
                        imported_count,
                        persisted_count,
                        skipped_encrypted,
                        skipped_expired,
                        local_storage_origins_count,
                        local_storage_entries_count,
                        skipped_app_bound_v20,
                        diagnostic_guidance,
                    })) => {
                        this.recorder.last_imported_cookie_count = imported_count;
                        this.recorder.last_persisted_cookie_count = persisted_count;
                        this.login_import.feedback = LoginImportFeedback::Imported {
                            browser_name: browser_name.clone(),
                            profile_name: profile_name.clone(),
                            imported_count,
                            skipped_encrypted,
                            skipped_expired,
                            local_storage_origins_count,
                            local_storage_entries_count,
                            skipped_app_bound_v20,
                            diagnostic_guidance,
                        };
                        if imported_count > 0 || local_storage_entries_count > 0 {
                            this.status_banner = Some(if is_zh {
                                if local_storage_entries_count > 0 {
                                    format!(
                                        "已从 {browser_name}（{profile_name}）导入 {imported_count} 条 Cookie 与 {local_storage_entries_count} 条 LocalStorage，正在刷新页面…"
                                    )
                                } else {
                                    format!(
                                        "已从 {browser_name}（{profile_name}）导入 {imported_count} 条本机登录态，正在刷新页面…"
                                    )
                                }
                            } else if local_storage_entries_count > 0 {
                                format!(
                                    "Imported {imported_count} cookie(s) and {local_storage_entries_count} LocalStorage item(s) from {browser_name} ({profile_name}); reloading…"
                                )
                            } else {
                                format!(
                                    "Imported {imported_count} local login cookie(s) from {browser_name} ({profile_name}); reloading…"
                                )
                            });
                            cx.emit(
                                crate::views::browser::design_mode::BrowserWorkspaceEvent::BrowserDataMutated {
                                    kind: crate::views::browser::design_mode::BrowserDataMutationKind::ImportedData,
                                },
                            );
                            this.reload(cx);
                        } else {
                            cx.notify();
                        }
                    }
                    Ok(Ok(LocalImportOutcome::PermissionDeniedTcc { path, guidance })) => {
                        this.login_import.feedback =
                            LoginImportFeedback::PermissionDeniedTcc { path, guidance };
                        cx.notify();
                    }
                    Ok(Ok(LocalImportOutcome::NotFound)) => {
                        this.login_import.feedback = LoginImportFeedback::NotFound;
                        cx.notify();
                    }
                    Ok(Ok(LocalImportOutcome::Error(err))) | Ok(Err(err)) | Err(err) => {
                        this.login_import.feedback = LoginImportFeedback::Error(err);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Toolbar button for 1-click 「导入本机浏览器登录态」 inside `render_opencode_address_row`.
    pub(crate) fn render_login_import_toolbar_button(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open = self.login_import.open;
        let busy = matches!(
            self.login_import.feedback,
            LoginImportFeedback::Probing | LoginImportFeedback::Importing { .. }
        );
        div()
            .id("fabushi-browser-login-import-btn")
            .h(px(28.0))
            .px(px(8.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(if open {
                ob.accent_soft()
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(if open {
                ob.accent()
            } else {
                ob.border_hairline()
            })
            .hover(|s| s.bg(ob.bg_control_hover()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.toggle_login_import_popover(cx);
                    cx.stop_propagation();
                }),
            )
            .child(openbot_browser_icon(
                if busy {
                    OpenBotBrowserIcon::LoaderSpin
                } else {
                    OpenBotBrowserIcon::Cookie
                },
                13.0,
                if open {
                    ob.accent_text()
                } else {
                    ob.text_secondary()
                },
            ))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if open {
                        ob.accent_text()
                    } else {
                        ob.text_secondary()
                    })
                    .child(if is_zh { "导入登录态" } else { "Import Logins" }),
            )
    }

    /// Empty-state / New Tab Home Page CTA button for 「导入本机浏览器登录态」.
    pub(crate) fn render_login_import_home_cta(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id("fabushi-browser-home-login-import-cta")
            .h(px(32.0))
            .px(px(14.0))
            .rounded_full()
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .hover(|s| s.bg(ob.bg_control_hover()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.toggle_login_import_popover(cx);
                    cx.stop_propagation();
                }),
            )
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::Cookie,
                13.5,
                ob.accent_text(),
            ))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .child(if is_zh {
                        "导入本机浏览器登录态"
                    } else {
                        "Import Local Browser Logins"
                    }),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_full()
                    .bg(ob.bg_surface_raised())
                    .text_size(px(10.0))
                    .text_color(ob.text_muted())
                    .child(if is_zh { "仅本机 · 零云端上传" } else { "Local-only" }),
            )
    }

    /// Deferred overlay popover showing detected Chrome/Edge/Brave/Arc profiles, 1-click import,
    /// imported cookie count, macOS Keychain/TCC guidance, and zero-cloud-upload guarantee.
    pub(crate) fn render_login_import_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.login_import.open {
            return None;
        }
        let feedback_row = format_login_import_feedback(&self.login_import.feedback, is_zh);
        let busy = matches!(
            self.login_import.feedback,
            LoginImportFeedback::Probing | LoginImportFeedback::Importing { .. }
        );
        let profiles = self.login_import.detected_profiles.clone();

        let mut list = div().w_full().flex().flex_col().gap(px(4.0));
        if profiles.is_empty() && !busy {
            list = list.child(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .child(if is_zh {
                                "使用默认本机 Chrome / Chromium 配置尝试导入"
                            } else {
                                "Try importing from default local Chrome / Chromium profile"
                            }),
                    )
                    .child(
                        div()
                            .id("fabushi-login-import-default-chrome")
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.import_login_cookies_from_local_profile(
                                        "Chrome".to_string(),
                                        "Default".to_string(),
                                        None,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "一键导入" } else { "Import" }),
                    ),
            );
        } else {
            for (idx, prof) in profiles.into_iter().take(6).enumerate() {
                let b_id = prof.browser_id.clone();
                let b_name = prof.browser_name.clone();
                let p_name = prof.profile_name.clone();
                let engine = prof.engine;
                let profile_dir = prof.profile_dir.clone();
                let path = prof.cookies_db_path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("fabushi-login-profile-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(format!("{} · {}", prof.browser_name, prof.profile_name)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(ob.text_muted())
                                        .truncate()
                                        .child(prof.cookies_db_path.display().to_string()),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("fabushi-login-import-run-{idx}")))
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .when(!busy, |el| {
                                    el.cursor_pointer().hover(|s| s.bg(ob.accent_hover()))
                                })
                                .when(busy, |el| el.opacity(0.5))
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if !matches!(
                                            this.login_import.feedback,
                                            LoginImportFeedback::Importing { .. }
                                        ) {
                                            this.import_login_profile_full(
                                                b_id.clone(),
                                                b_name.clone(),
                                                p_name.clone(),
                                                engine,
                                                Some(profile_dir.clone()),
                                                Some(path.clone()),
                                                cx,
                                            );
                                        }
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(if is_zh { "导入" } else { "Import" }),
                        ),
                );
            }
        }

        let card = div()
            .id("fabushi-login-import-popover")
            .w(px(340.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Header
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::Cookie,
                                14.0,
                                ob.accent_text(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh {
                                        "导入本机浏览器登录态"
                                    } else {
                                        "Import Local Browser Logins"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("fabushi-login-import-rescan")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(5.0))
                                    .hover(|s| s.bg(ob.hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.probe_local_browser_login_sources(cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(openbot_browser_icon(
                                        OpenBotBrowserIcon::RotateCw,
                                        11.5,
                                        ob.text_secondary(),
                                    )),
                            )
                            .child(
                                div()
                                    .id("fabushi-login-import-close")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(5.0))
                                    .hover(|s| s.bg(ob.hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.login_import.open = false;
                                            cx.notify();
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(openbot_browser_icon(
                                        OpenBotBrowserIcon::CloseX,
                                        11.5,
                                        ob.text_secondary(),
                                    )),
                            ),
                    ),
            )
            // Zero-cloud-upload privacy guarantee badge
            .child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.10))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.30))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Lock,
                        11.5,
                        ob.success(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(10.5))
                            .text_color(ob.text_secondary())
                            .child(if is_zh {
                                "只读复制本机 Chrome / Arc / Edge / Brave / Firefox Cookie 与 LocalStorage 到 Fabushi 本地浏览器，全程零云端上传。"
                            } else {
                                "Read-only local copy of Chrome / Arc / Edge / Brave / Firefox cookies & LocalStorage into Fabushi on this device. Zero cloud upload."
                            }),
                    ),
            )
            // Detected browser profiles list
            .child(list)
            // Transparent feedback / macOS Keychain TCC guidance
            .when_some(feedback_row, |col, (is_warn, msg)| {
                let tint = if is_warn { 0xF59E0B } else { 0x10B981 };
                col.child(
                    div()
                        .id("fabushi-login-import-feedback")
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(7.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(tint, 0.12))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(tint, 0.38))
                        .text_size(px(11.0))
                        .text_color(ob.text_primary())
                        .child(msg),
                )
            });

        Some(
            div()
                .id("fabushi-login-import-overlay")
                .absolute()
                .top(px(84.0))
                .right(px(16.0))
                .child(card)
                .into_any_element(),
        )
    }
}
