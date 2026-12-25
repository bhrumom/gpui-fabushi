//! **Fabushi Fingerprint Browser Studio & Multi-Profile UX** (`v2.57.0`).
//!
//! Renders:
//! 1. Toolbar profile pill (`#browser-profile-pill`): hue dot, profile name, OS · Country/Direct,
//!    live proxy status dot, audit score badge, chevron.
//! 2. Floating 310px Profile Switcher Popover (deferred layer in `openbot_full_view.rs`):
//!    active environment header, 1-click profile switcher list, quick actions.
//! 3. Inspector `Profiles` tab (`render_fingerprint_or_session_tab`): segmented switcher between
//!    **Fingerprint Studio** (`Presets` | `Proxy` | `Surface` | `Audit`) and **Cookies & Vault**
//!    (delegating cleanly to `recorder_panel::render_session_tab`).
//! 4. Live `BrowserWorkspace` actions backed by `bot_browser::FingerprintProfileManager`,
//!    `ProxyBridgeManager`, `CefEngineHostPool`, and `browser_policy::audit_fingerprint_profile`.

use std::sync::Arc;
use std::time::Duration;

use bot_browser::engine::{ContextKind, OpenTabOptions, RemoteProxyConfig};
use bot_browser::{
    probe_exit_geo, CreateFingerprintProfileInput, FingerprintProfileRecord,
    UpdateFingerprintProfilePatch,
};
use browser_policy::{NoiseMode, ProxyProtocol, WebRtcPolicyMode};
use gpui::prelude::FluentBuilder;
use gpui::*;
use zeroize::Zeroize;

use crate::views::browser::BrowserDataMutationKind;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::TdesktopThemePalette;
use crate::views::browser::design_mode::BrowserWorkspaceEvent;
use crate::views::browser::fingerprint_state::{
    build_proxy_spec_from_drafts, grade_badge_rgb, grade_label, noise_mode_label,
    os_badge_for_template, proxy_protocol_label, score_badge_rgb, severity_label, severity_rgb,
    short_seed_preview, webrtc_mode_label, FingerprintProfileUiItem, FingerprintStudioSection,
    ProxyHealthUi, SessionInspectorSubTab, FINGERPRINT_HUE_SWATCHES, FP_STATUS_AMBER_RGB,
    FP_STATUS_GREEN_RGB, FP_STATUS_RED_RGB,
};
use crate::views::browser::openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, OpenBotBrowserIcon,
};
use crate::views::browser::openbot_session::{
    BROWSER_ADDRESS_ROW_HEIGHT_PX, BROWSER_FULL_TOP_HEIGHT_PX, BROWSER_NEW_TAB_URL,
};
use crate::views::browser::recorder_panel::render_session_tab;
use crate::views::browser::workspace::{
    resolve_browser_tokio_handle, run_on_tokio, ActiveBrowserInput, BrowserInspectorTab,
    BrowserWorkspace,
};
use crate::views::browser::BrowserEngineKind;
use crate::views::tdesktop_theme::tr_str;

fn soft_rgba(color: Rgba, alpha: f32) -> Rgba {
    Rgba {
        r: color.r,
        g: color.g,
        b: color.b,
        a: alpha,
    }
}

fn rgb_alpha(hex: u32, alpha: f32) -> Rgba {
    TdesktopThemePalette::rgba_with_alpha(hex, alpha)
}

fn fp_input_box(
    id: impl Into<ElementId>,
    value: &str,
    placeholder: &str,
    target: ActiveBrowserInput,
    active: &ActiveBrowserInput,
    masked: bool,
    pal: TdesktopThemePalette,
    ob: &OpenBotPalette,
    cx: &mut Context<BrowserWorkspace>,
) -> Stateful<Div> {
    let is_active = target == *active;
    let target_clone = target.clone();
    div()
        .id(id)
        .w_full()
        .h(px(30.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .bg(if is_active {
            ob.bg_surface()
        } else {
            ob.bg_control()
        })
        .border_1()
        .border_color(if is_active {
            ob.accent()
        } else {
            ob.border_hairline()
        })
        .hover(|s| {
            if is_active {
                s
            } else {
                s.bg(ob.bg_control_hover())
            }
        })
        .cursor_text()
        .flex()
        .items_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                crate::components::ui::notify_caret_activity();
                this.set_active_input(target_clone.clone(), Some(window), cx);
                cx.stop_propagation();
            }),
        )
        .child(crate::components::ui::render_unified_single_line_input(
            value,
            None,
            placeholder,
            is_active,
            masked,
            false,
            12.0,
            crate::components::ui::ImeAnchorKey::BrowserInput,
            &pal,
        ))
}

fn studio_card(ob: &OpenBotPalette) -> Div {
    div()
        .w_full()
        .p(px(10.0))
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0))
}

fn studio_section_label(text: impl Into<String>, ob: &OpenBotPalette) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ob.text_muted())
        .child(text.into())
}

fn studio_pill_btn(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    selected: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&mut BrowserWorkspace, &mut Context<BrowserWorkspace>) + 'static,
    cx: &mut Context<BrowserWorkspace>,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(if selected {
            ob.accent()
        } else {
            ob.bg_control()
        })
        .border_1()
        .border_color(if selected {
            ob.accent()
        } else {
            ob.border_hairline()
        })
        .hover(|s| {
            if selected {
                s.bg(ob.accent_hover())
            } else {
                s.bg(ob.bg_control_hover())
            }
        })
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if selected {
            rgb(0xFFFFFF)
        } else {
            ob.text_secondary()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.stop_propagation();
            }),
        )
        .child(label.into())
}

fn studio_action_btn(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    primary: bool,
    danger: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&mut BrowserWorkspace, &mut Context<BrowserWorkspace>) + 'static,
    cx: &mut Context<BrowserWorkspace>,
) -> Stateful<Div> {
    let (bg, border, fg, hover_bg) = if danger {
        (
            soft_rgba(ob.danger(), 0.14),
            soft_rgba(ob.danger(), 0.35),
            ob.danger(),
            soft_rgba(ob.danger(), 0.22),
        )
    } else if primary {
        (ob.accent(), ob.accent(), rgb(0xFFFFFF), ob.accent_hover())
    } else {
        (
            ob.bg_control(),
            ob.border_hairline(),
            ob.text_primary(),
            ob.bg_control_hover(),
        )
    };
    div()
        .id(id)
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .hover(move |s| s.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.stop_propagation();
            }),
        )
        .child(label.into())
}

// ============================================================================
// Live BrowserWorkspace Fingerprint Studio Actions
// ============================================================================

impl BrowserWorkspace {
    fn sync_runtime_chromium_major(&self) {
        if let Some(ref mgr) = self.fingerprint_manager {
            let major = self.cef_host.engine_diagnostics().chromium_major;
            if (90..=300).contains(&major) {
                mgr.set_runtime_chromium_major(major);
            }
        }
    }

    /// Reloads all persistent fingerprint profiles from SQLite into `self.fingerprint`.
    pub fn refresh_fingerprint_profiles(&mut self, cx: &mut Context<Self>) {
        self.sync_runtime_chromium_major();
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let active_id = self.active_profile_id.clone();
        match self.fingerprint.sync_from_manager(&mgr, &active_id) {
            Ok(()) => {
                if let Some(sel_id) = self.fingerprint.selected_profile_id.clone() {
                    if let Ok(report) = mgr.audit_profile(&sel_id, None, None) {
                        self.fingerprint.set_profile_audit(&sel_id, report);
                    }
                }
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err));
            }
        }
        cx.notify();
    }

    /// Opens the right Inspector drawer straight onto Fingerprint Studio (`section`) and selects `profile_id`.
    pub fn open_fingerprint_studio(
        &mut self,
        profile_id: Option<&str>,
        section: FingerprintStudioSection,
        cx: &mut Context<Self>,
    ) {
        self.close_all_browser_popovers();
        self.inspector_open = true;
        self.inspector_tab = BrowserInspectorTab::Session;
        self.fingerprint.session_subtab = SessionInspectorSubTab::FingerprintStudio;
        self.fingerprint.studio_section = section;
        self.refresh_fingerprint_profiles(cx);
        if let Some(pid) = profile_id {
            if self.fingerprint.select_profile(pid) {
                if let Some(ref mgr) = self.fingerprint_manager {
                    if let Ok(report) = mgr.audit_profile(pid, None, None) {
                        self.fingerprint.set_profile_audit(pid, report);
                    }
                }
            }
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    /// Creates a new persistent fingerprint profile from a curated Layer 0 real-device template.
    pub fn create_fingerprint_profile_from_template(
        &mut self,
        template_id: &str,
        custom_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.language_id.starts_with("zh");
        self.sync_runtime_chromium_major();
        let Some(mgr) = self.fingerprint_manager.clone() else {
            self.fingerprint.status_banner = Some((
                true,
                if is_zh {
                    "指纹环境存储尚未初始化。".to_string()
                } else {
                    "Fingerprint profile store is not available.".to_string()
                },
            ));
            cx.notify();
            return;
        };

        let tpl_label = self
            .fingerprint
            .templates
            .iter()
            .find(|t| t.id == template_id)
            .map(|t| os_badge_for_template(&t.id, t.os_family))
            .unwrap_or_else(|| template_id.to_string());
        let next_idx = self.fingerprint.profiles.len() + 1;
        let resolved_name = custom_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{tpl_label} #{next_idx}"));
        let hue = FINGERPRINT_HUE_SWATCHES[self.fingerprint.profiles.len() % FINGERPRINT_HUE_SWATCHES.len()];

        match mgr.create_profile(CreateFingerprintProfileInput {
            name: Some(resolved_name.clone()),
            template_id: Some(template_id.to_string()),
            color_hue: Some(hue),
            bot_accessible: Some(true),
            auto_from_proxy: Some(true),
            ..Default::default()
        }) {
            Ok(rec) => {
                let pid = rec.spec.profile_id.clone();
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                if let Ok(report) = mgr.audit_profile(&pid, None, None) {
                    self.fingerprint.set_profile_audit(&pid, report);
                }
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        format!("已创建指纹环境「{resolved_name}」。")
                    } else {
                        format!("Created fingerprint profile \"{resolved_name}\".")
                    },
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Settings,
                });
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((
                    true,
                    if is_zh {
                        format!("创建环境失败：{err}")
                    } else {
                        format!("Failed creating profile: {err}")
                    },
                ));
            }
        }
        cx.notify();
    }

    /// Switches the active browser workspace tab/session to `profile_id` (or `"default"`).
    ///
    /// For proxied fingerprint profiles, starts the authenticated loopback `LocalProxyBridge`
    /// asynchronously and fails closed if the bridge cannot start (never leaks unproxied traffic).
    pub fn switch_to_fingerprint_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let trimmed = profile_id.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let is_zh = self.language_id.starts_with("zh");
        self.fingerprint.switcher_popover_open = false;

        if trimmed == "default" {
            let active_key = self
                .session
                .active_tab_id
                .clone()
                .unwrap_or_else(|| self.active_session_id.clone());
            let prev_pid = self.tab_profile_id(&active_key);
            self.fingerprint.active_profile_id = "default".to_string();
            if let Some(tab) = self.session.active_tab_mut() {
                tab.profile_id = "default".to_string();
                tab.profile_hue = None;
                tab.proxy_name = None;
            }
            let active_space_id = self.task_spaces.active_space_id.clone();
            self.task_spaces
                .set_space_profile(&active_space_id, None, None, None);
            self.session_registry.clear_tab_profile(&active_key);
            if let Some(ref orch) = self.orchestrator {
                orch.unbind_session_profile(&active_key);
                if self.active_session_id != active_key {
                    orch.unbind_session_profile(&self.active_session_id);
                }
            }
            let was_pooled = self
                .tab_cef_hosts
                .get(&active_key)
                .is_some_and(|h| !Arc::ptr_eq(h, &self.cef_host))
                || BrowserWorkspace::is_fingerprint_profile_id(&prev_pid);
            if was_pooled {
                if let Some(old_tid) = self.tab_cef_ids.remove(&active_key) {
                    let old_host = self
                        .tab_cef_hosts
                        .remove(&active_key)
                        .unwrap_or_else(|| Arc::clone(&self.cef_host));
                    old_host.set_tab_ui_attached(old_tid, false);
                    old_host.close_tab(old_tid);
                } else {
                    self.tab_cef_hosts.remove(&active_key);
                }
                if BrowserWorkspace::is_fingerprint_profile_id(&prev_pid) {
                    if let Some(ref pool) = self.cef_host_pool {
                        pool.schedule_idle_shutdown_if_empty(&prev_pid);
                    }
                }
                if self.active_engine == BrowserEngineKind::CefEngine {
                    let target_url = if !self.current_url.trim().is_empty() {
                        self.current_url.clone()
                    } else {
                        BROWSER_NEW_TAB_URL.to_string()
                    };
                    let new_tid = self.ensure_cef_tab_for_key(&active_key, &target_url, cx);
                    self.active_session_id = active_key.clone();
                    let backend: Arc<dyn bot_browser::BrowserSessionBackend> = Arc::new(
                        bot_browser::engine::CefEngineBackend::new(Arc::clone(&self.cef_host), new_tid),
                    );
                    self.register_current_backend_with_registry(backend, cx);
                    if !BrowserWorkspace::is_headless_or_offline_env()
                        && self.cef_host.is_installed()
                        && !self.cef_host.is_connected()
                    {
                        self.cef_host.connect_async();
                    }
                }
            }
            self.switch_profile("default".to_string(), cx);
            self.fingerprint.status_banner = Some((
                false,
                if is_zh {
                    "已切回默认浏览环境。".to_string()
                } else {
                    "Switched back to Default browser profile.".to_string()
                },
            ));
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
            return;
        }

        self.sync_runtime_chromium_major();
        let Some(mgr) = self.fingerprint_manager.clone() else {
            self.switch_profile(trimmed, cx);
            return;
        };
        let record = match mgr.get_profile(&trimmed) {
            Ok(r) => r,
            Err(err) => {
                self.fingerprint.status_banner = Some((
                    true,
                    if is_zh {
                        format!("加载指纹环境失败：{err}")
                    } else {
                        format!("Failed loading fingerprint profile: {err}")
                    },
                ));
                cx.notify();
                return;
            }
        };

        if record.spec.proxy.is_proxied() {
            let creds_res = mgr.resolve_proxy_credentials(&trimmed);
            let creds = match creds_res {
                Ok(c) => c,
                Err(err) => {
                    self.fingerprint.set_profile_proxy_health(
                        &trimmed,
                        ProxyHealthUi::Error(err.to_string()),
                    );
                    self.fingerprint.status_banner = Some((
                        true,
                        if is_zh {
                            format!("代理凭据解锁失败（已阻断直连）：{err}")
                        } else {
                            format!("Proxy credentials failed (fail-closed): {err}")
                        },
                    ));
                    cx.notify();
                    return;
                }
            };

            self.fingerprint
                .set_profile_proxy_health(&trimmed, ProxyHealthUi::Checking);
            let bridges = Arc::clone(&self.proxy_bridges);
            let pid = trimmed.clone();
            let proxy_spec = record.spec.proxy.clone();
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = run_on_tokio(&handle, async move {
                    bridges
                        .ensure_bridge(&pid, &proxy_spec, creds.as_deref())
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
                let _ = weak.update(app, |this, cx| {
                    let is_zh = this.language_id.starts_with("zh");
                    match res {
                        Ok(Ok(Some(remote_proxy))) => {
                            this.apply_activated_fingerprint_record(
                                record,
                                Some(remote_proxy),
                                cx,
                            );
                        }
                        Ok(Ok(None)) => {
                            let err = "proxy bridge returned no loopback endpoint".to_string();
                            this.cef_host.set_profile_proxy(&trimmed, None);
                            if let Some(ref pool) = this.cef_host_pool {
                                pool.set_profile_proxy(&trimmed, None);
                            }
                            this.fingerprint.set_profile_proxy_health(
                                &trimmed,
                                ProxyHealthUi::Error(err.clone()),
                            );
                            this.fingerprint.status_banner = Some((
                                true,
                                if is_zh {
                                    format!("本地代理桥未返回出口（Fail-Closed 已阻断切换）：{err}")
                                } else {
                                    format!("Proxy bridge returned no endpoint (fail-closed): {err}")
                                },
                            ));
                            cx.notify();
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.cef_host.set_profile_proxy(&trimmed, None);
                            if let Some(ref pool) = this.cef_host_pool {
                                pool.set_profile_proxy(&trimmed, None);
                            }
                            this.fingerprint.set_profile_proxy_health(
                                &trimmed,
                                ProxyHealthUi::Error(err.clone()),
                            );
                            this.fingerprint.status_banner = Some((
                                true,
                                if is_zh {
                                    format!("本地代理桥启动失败（Fail-Closed 已阻断切换）：{err}")
                                } else {
                                    format!("Proxy bridge failed (fail-closed): {err}")
                                },
                            ));
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            cx.notify();
        } else {
            self.proxy_bridges.stop_bridge(&trimmed);
            self.apply_activated_fingerprint_record(record, None, cx);
        }
    }

    fn apply_activated_fingerprint_record(
        &mut self,
        record: FingerprintProfileRecord,
        remote_proxy: Option<RemoteProxyConfig>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.language_id.starts_with("zh");
        let pid = record.spec.profile_id.clone();
        let display_name = record.spec.name.clone();
        let hue = record.color_hue % 360;
        let proxy_tag = if record.spec.proxy.is_proxied() {
            record
                .last_exit_geo
                .as_ref()
                .and_then(|g| g.country_code.clone())
                .or_else(|| Some(record.spec.proxy.display_redacted()))
        } else {
            None
        };

        let active_key = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        let prev_pid = self.tab_profile_id(&active_key);

        let pooled_host = self
            .cef_host_pool
            .as_ref()
            .and_then(|pool| pool.get_or_create_host(&pid, &record.spec.locale_geo.locale).ok());
        let Some(pooled_host) = pooled_host else {
            self.fingerprint.status_banner = Some((
                true,
                if is_zh {
                    "隔离指纹宿主池未就绪，无法切换至隔离指纹环境（已阻断非隔离回退）。".to_string()
                } else {
                    "Isolated fingerprint host pool is unavailable (fail-closed: refused non-isolated fallback).".to_string()
                },
            ));
            cx.notify();
            return;
        };

        let cef_installed = pooled_host.is_installed() || self.cef_host.is_installed();
        if !cef_installed && !BrowserWorkspace::is_headless_or_offline_env() {
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            self.cef_host.start_install(&handle);
            self.fingerprint.status_banner = Some((
                true,
                if is_zh {
                    format!(
                        "隔离指纹环境「{display_name}」依赖 Fabushi Chromium 引擎，正在后台安装中，请稍后再切换（已拒绝在非隔离 WKWebView 中打开）。"
                    )
                } else {
                    format!(
                        "Isolated fingerprint profile \"{display_name}\" requires the Fabushi Chromium engine (installing in background; refused to open in shared WKWebView)."
                    )
                },
            ));
            cx.notify();
            return;
        }

        if let Some(ref mgr) = self.fingerprint_manager {
            let _ = mgr.touch_profile_used(&pid);
        }
        pooled_host.set_color_scheme(self.palette.openbot_palette().scheme.is_dark());
        // Only push `set_profile_proxy` when a loopback proxy is active; NEVER call
        // `set_profile_proxy(&pid, None)` on a Direct profile (which suspends the context).
        if let Some(ref cfg) = remote_proxy {
            pooled_host.set_profile_proxy(&pid, Some(cfg.clone()));
        }

        self.active_profile_id = pid.clone();
        self.recorder.profile_draft = pid.clone();
        if !self.recorder.available_profiles.contains(&pid) {
            self.recorder.available_profiles.push(pid.clone());
        }
        self.fingerprint.active_profile_id = pid.clone();
        let _ = self.fingerprint.select_profile(&pid);

        if let Some(tab) = self.session.active_tab_mut() {
            tab.profile_id = pid.clone();
            tab.profile_hue = Some(hue);
            tab.proxy_name = proxy_tag;
        }
        let active_space_id = self.task_spaces.active_space_id.clone();
        self.task_spaces.set_space_profile(
            &active_space_id,
            Some(pid.clone()),
            Some(display_name.clone()),
            Some(hue),
        );

        let target_url = if !self.current_url.trim().is_empty() {
            self.current_url.clone()
        } else {
            BROWSER_NEW_TAB_URL.to_string()
        };
        let accept_language = (!record.spec.locale_geo.accept_language.trim().is_empty())
            .then(|| record.spec.locale_geo.accept_language.clone());

        // Tear down any existing WKWebView on this tab and promote the viewport to CEF so
        // fingerprint isolation ALWAYS runs on the dedicated per-profile CEF host process.
        self.set_native_webview_hidden(true);
        self.destroy_wkwebview_for_tab(&active_key);
        self.active_engine = BrowserEngineKind::CefEngine;

        // Close the prior CEF tab on its previous host BEFORE opening the new isolated context.
        if let Some(old_tid) = self.tab_cef_ids.remove(&active_key) {
            let old_host = self
                .tab_cef_hosts
                .remove(&active_key)
                .unwrap_or_else(|| Arc::clone(&self.cef_host));
            old_host.set_tab_ui_attached(old_tid, false);
            old_host.close_tab(old_tid);
        } else {
            self.tab_cef_hosts.remove(&active_key);
        }
        if prev_pid != pid && BrowserWorkspace::is_fingerprint_profile_id(&prev_pid) {
            if let Some(ref pool) = self.cef_host_pool {
                pool.schedule_idle_shutdown_if_empty(&prev_pid);
            }
        }

        let ctx = ContextKind::FingerprintProfile {
            profile_id: pid.clone(),
            proxy: remote_proxy,
            accept_language,
        };
        let opts = OpenTabOptions::default()
            .with_context(ctx)
            .with_profile_id(&pid)
            .with_fingerprint(record.spec.clone());
        let new_cef_tid = pooled_host.open_tab_with_options(&target_url, opts);
        self.tab_cef_ids.insert(active_key.clone(), new_cef_tid);
        self.tab_cef_hosts
            .insert(active_key.clone(), Arc::clone(&pooled_host));
        self.session_registry.set_tab_profile(&active_key, &pid);
        if let Some(ref orch) = self.orchestrator {
            let _ = orch.bind_session_profile(&active_key, &pid);
        }
        pooled_host.set_tab_ui_attached(new_cef_tid, true);
        self.sync_cef_visibility(cx);
        if let Some(ref surface) = self.cef_surface {
            let host_clone = Arc::clone(&pooled_host);
            surface.update(cx, |s, scx| {
                s.set_host_and_tab(host_clone, new_cef_tid, scx);
            });
        }
        pooled_host.focus_tab(new_cef_tid);
        if !BrowserWorkspace::is_headless_or_offline_env()
            && pooled_host.is_installed()
            && !pooled_host.is_connected()
        {
            pooled_host.connect_async();
        }
        self.active_session_id = active_key;
        let backend: Arc<dyn bot_browser::BrowserSessionBackend> = Arc::new(
            bot_browser::engine::CefEngineBackend::new(Arc::clone(&pooled_host), new_cef_tid),
        );
        self.register_current_backend_with_registry(backend, cx);

        if let Some(ref mgr) = self.fingerprint_manager {
            if let Ok(report) = mgr.audit_profile(&pid, None, None) {
                self.fingerprint.set_profile_audit(&pid, report);
            }
        }
        self.fingerprint.status_banner = Some((
            false,
            if is_zh {
                format!("已切换至隔离指纹环境「{display_name}」。")
            } else {
                format!("Switched to isolated fingerprint profile \"{display_name}\".")
            },
        ));
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    /// Saves profile name, color hue, and notes to `FingerprintProfileManager`.
    pub fn save_fingerprint_identity(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let name = self.fingerprint.name_draft.trim().to_string();
        if name.is_empty() {
            self.fingerprint.status_banner = Some((
                true,
                if is_zh {
                    "环境名称不能为空。".to_string()
                } else {
                    "Profile name cannot be empty.".to_string()
                },
            ));
            cx.notify();
            return;
        }
        let patch = UpdateFingerprintProfilePatch {
            name: Some(name.clone()),
            notes: Some(self.fingerprint.notes_draft.trim().to_string()),
            color_hue: Some(self.fingerprint.color_hue_draft % 360),
            ..Default::default()
        };
        self.update_fingerprint_surface_patch(
            patch,
            &format!("已保存环境「{name}」的基本信息。"),
            &format!("Saved identity for \"{name}\"."),
            cx,
        );
        if self.active_profile_id == pid {
            if let Some(tab) = self.session.active_tab_mut() {
                tab.profile_hue = Some(self.fingerprint.color_hue_draft % 360);
            }
            let sid = self.task_spaces.active_space_id.clone();
            self.task_spaces.set_space_profile(
                &sid,
                Some(pid),
                Some(name),
                Some(self.fingerprint.color_hue_draft % 360),
            );
        }
    }

    pub fn set_fingerprint_color_hue(&mut self, hue: u16, cx: &mut Context<Self>) {
        self.fingerprint.color_hue_draft = hue % 360;
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            cx.notify();
            return;
        };
        let patch = UpdateFingerprintProfilePatch {
            color_hue: Some(hue % 360),
            ..Default::default()
        };
        self.update_fingerprint_surface_patch(patch, "已更新环境标识色。", "Updated profile color.", cx);
        if self.active_profile_id == pid {
            if let Some(tab) = self.session.active_tab_mut() {
                tab.profile_hue = Some(hue % 360);
            }
        }
    }

    /// Validates proxy inputs against Layer 0 SSRF policy, seals credentials into `CredentialVault`,
    /// zeroizes in-memory secret drafts, and live-updates any active proxy bridge & CEF host.
    pub fn save_fingerprint_proxy(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };

        let had_proxied = self
            .fingerprint
            .selected_profile()
            .is_some_and(|p| p.is_proxied());
        let had_stored_creds = self
            .fingerprint
            .selected_profile()
            .is_some_and(|p| p.proxy_has_credentials);
        let mut user_opt = (!self.fingerprint.proxy_user_draft.trim().is_empty())
            .then(|| self.fingerprint.proxy_user_draft.trim().to_string());
        let mut pass_opt = (!self.fingerprint.proxy_pass_draft.is_empty())
            .then(|| self.fingerprint.proxy_pass_draft.clone());
        let has_new_creds = user_opt.is_some() || pass_opt.is_some();

        let proxy_spec = match build_proxy_spec_from_drafts(
            &pid,
            self.fingerprint.proxy_protocol,
            &self.fingerprint.proxy_host_draft,
            &self.fingerprint.proxy_port_draft,
            has_new_creds,
            had_stored_creds,
            self.fingerprint.proxy_remote_dns,
            self.fingerprint.proxy_fail_closed,
            is_zh,
        ) {
            Ok(spec) => spec,
            Err(err) => {
                if let Some(ref mut u) = user_opt {
                    u.zeroize();
                }
                if let Some(ref mut p) = pass_opt {
                    p.zeroize();
                }
                self.fingerprint.status_banner = Some((true, err));
                cx.notify();
                return;
            }
        };

        let save_res = mgr.set_proxy_with_credentials(
            &pid,
            proxy_spec.clone(),
            user_opt.as_deref(),
            pass_opt.as_deref(),
        );
        // Always zeroize transient credentials immediately after vault seal attempt.
        if let Some(ref mut u) = user_opt {
            u.zeroize();
        }
        if let Some(ref mut p) = pass_opt {
            p.zeroize();
        }
        self.fingerprint.clear_sensitive_drafts();

        match save_res {
            Ok(updated) => {
                let _ = mgr.update_profile(
                    &pid,
                    UpdateFingerprintProfilePatch {
                        auto_from_proxy: Some(self.fingerprint.auto_align_geo),
                        ..Default::default()
                    },
                );
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                if let Ok(report) = mgr.audit_profile(&pid, None, None) {
                    self.fingerprint.set_profile_audit(&pid, report);
                }

                if !updated.spec.proxy.is_proxied() {
                    self.proxy_bridges.stop_bridge(&pid);
                    if let Some(ref pool) = self.cef_host_pool {
                        pool.shutdown_profile(&pid);
                    }
                    if had_proxied {
                        self.cef_host.set_profile_proxy(&pid, None);
                    }
                    self.fingerprint
                        .set_profile_proxy_health(&pid, ProxyHealthUi::Direct);
                    if self.active_profile_id == pid {
                        if let Some(tab) = self.session.active_tab_mut() {
                            tab.proxy_name = None;
                        }
                    }
                } else {
                    let proxy_redacted = updated.spec.proxy.display_redacted();
                    if self.active_profile_id == pid {
                        if let Some(tab) = self.session.active_tab_mut() {
                            tab.proxy_name = Some(proxy_redacted);
                        }
                    }
                    // Refresh running proxy bridge asynchronously if active.
                    let creds = mgr.resolve_proxy_credentials(&pid).ok().flatten();
                    let bridges = Arc::clone(&self.proxy_bridges);
                    let host = Arc::clone(&self.cef_host);
                    let pool = self.cef_host_pool.clone();
                    let pid_bg = pid.clone();
                    let spec_bg = updated.spec.proxy.clone();
                    let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let res = run_on_tokio(&handle, async move {
                            bridges
                                .ensure_bridge(&pid_bg, &spec_bg, creds.as_deref())
                                .await
                                .map_err(|e| e.to_string())
                        })
                        .await;
                        let _ = weak.update(app, |this, cx| {
                            match res {
                                Ok(Ok(Some(remote_cfg))) => {
                                    host.set_profile_proxy(&pid, Some(remote_cfg.clone()));
                                    if let Some(ref p) = pool {
                                        p.set_profile_proxy(&pid, Some(remote_cfg));
                                    }
                                }
                                Ok(Ok(None)) => {
                                    host.set_profile_proxy(&pid, None);
                                    if let Some(ref p) = pool {
                                        p.set_profile_proxy(&pid, None);
                                    }
                                    this.fingerprint.set_profile_proxy_health(
                                        &pid,
                                        ProxyHealthUi::Error(
                                            "proxy bridge returned no loopback endpoint"
                                                .to_string(),
                                        ),
                                    );
                                }
                                Ok(Err(err)) | Err(err) => {
                                    host.set_profile_proxy(&pid, None);
                                    if let Some(ref p) = pool {
                                        p.set_profile_proxy(&pid, None);
                                    }
                                    this.fingerprint.set_profile_proxy_health(
                                        &pid,
                                        ProxyHealthUi::Error(err),
                                    );
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }

                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        "代理设置已安全保存（凭据已加密存入本地 Vault）。".to_string()
                    } else {
                        "Proxy saved securely (credentials sealed in Vault).".to_string()
                    },
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((
                    true,
                    if is_zh {
                        format!("保存代理失败：{err}")
                    } else {
                        format!("Failed saving proxy: {err}")
                    },
                ));
            }
        }
        cx.notify();
    }

    pub fn clear_fingerprint_proxy_credentials(&mut self, cx: &mut Context<Self>) {
        self.fingerprint.clear_sensitive_drafts();
        let patch = UpdateFingerprintProfilePatch {
            clear_proxy_credentials: true,
            ..Default::default()
        };
        self.update_fingerprint_surface_patch(
            patch,
            "已清除该环境的 Vault 代理凭据。",
            "Cleared Vault proxy credentials for this profile.",
            cx,
        );
    }

    /// Probes the selected profile's proxy exit IP, latency, and geo asynchronously, optionally
    /// auto-aligning timezone/locale/geolocation and refreshing the consistency audit.
    pub fn test_fingerprint_proxy(&mut self, auto_align: bool, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };

        let record = match mgr.get_profile(&pid) {
            Ok(r) => r,
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
                cx.notify();
                return;
            }
        };
        let creds = match mgr.resolve_proxy_credentials(&pid) {
            Ok(c) => c,
            Err(err) => {
                self.fingerprint.set_profile_proxy_health(
                    &pid,
                    ProxyHealthUi::Error(err.to_string()),
                );
                self.fingerprint.status_banner = Some((true, err.to_string()));
                cx.notify();
                return;
            }
        };

        self.fingerprint.proxy_testing = true;
        self.fingerprint
            .set_profile_proxy_health(&pid, ProxyHealthUi::Checking);
        self.fingerprint.status_banner = Some((
            false,
            if is_zh {
                "正在探测出口 IP 与延迟…".to_string()
            } else {
                "Probing exit IP & latency…".to_string()
            },
        ));

        let proxy_spec = record.spec.proxy.clone();
        let pid_bg = pid.clone();
        let mgr_bg = Arc::clone(&mgr);
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let probe = probe_exit_geo(&proxy_spec, creds.as_deref(), Duration::from_secs(12))
                    .await
                    .map_err(|e| e.to_string())?;
                let (updated, audit) = mgr_bg
                    .record_exit_geo_and_audit(
                        &pid_bg,
                        Some(probe.exit_geo.clone()),
                        Some(probe.latency_ms),
                        auto_align,
                    )
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>((probe, updated, audit))
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                this.fingerprint.proxy_testing = false;
                let is_zh = this.language_id.starts_with("zh");
                match res {
                    Ok(Ok((probe, updated, audit))) => {
                        let cc = probe.exit_geo.country_code.clone();
                        let exit_ip = probe.exit_geo.exit_ip.clone();
                        let latency = probe.latency_ms;
                        let health = ProxyHealthUi::Connected {
                            latency_ms: latency,
                            exit_ip: exit_ip.clone(),
                            country: cc.clone(),
                        };
                        let _ = this
                            .fingerprint
                            .sync_from_manager(&mgr, &this.active_profile_id);
                        this.fingerprint.set_profile_proxy_health(&pid, health);
                        this.fingerprint.set_profile_audit(&pid, audit);
                        if this.fingerprint.selected_profile_id.as_deref() == Some(pid.as_str()) {
                            this.fingerprint.timezone_draft =
                                updated.spec.locale_geo.timezone.clone();
                            this.fingerprint.locale_draft = updated.spec.locale_geo.locale.clone();
                        }
                        this.push_live_fingerprint_update(&pid, &updated.spec);
                        let loc_str = cc.unwrap_or_else(|| "OK".to_string());
                        let ip_str = exit_ip.unwrap_or_else(|| "—".to_string());
                        this.fingerprint.status_banner = Some((
                            false,
                            if is_zh {
                                format!("探测成功：{loc_str} · {ip_str} · {latency}ms")
                            } else {
                                format!("Connected: {loc_str} · {ip_str} · {latency}ms")
                            },
                        ));
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.fingerprint
                            .set_profile_proxy_health(&pid, ProxyHealthUi::Error(err.clone()));
                        this.fingerprint.status_banner = Some((
                            true,
                            if is_zh {
                                format!("代理探测失败：{err}")
                            } else {
                                format!("Proxy probe failed: {err}")
                            },
                        ));
                    }
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves Timezone, Locale, Auto-Align Geo, and Notes on the selected fingerprint profile.
    pub fn save_fingerprint_surface(&mut self, cx: &mut Context<Self>) {
        let patch = UpdateFingerprintProfilePatch {
            timezone: (!self.fingerprint.timezone_draft.trim().is_empty())
                .then(|| self.fingerprint.timezone_draft.trim().to_string()),
            locale: (!self.fingerprint.locale_draft.trim().is_empty())
                .then(|| self.fingerprint.locale_draft.trim().to_string()),
            auto_from_proxy: Some(self.fingerprint.auto_align_geo),
            notes: Some(self.fingerprint.notes_draft.trim().to_string()),
            ..Default::default()
        };
        self.update_fingerprint_surface_patch(
            patch,
            "已保存指纹时区、语言与表面配置。",
            "Saved fingerprint timezone, locale & surface settings.",
            cx,
        );
    }

    /// Applies an `UpdateFingerprintProfilePatch` to the selected profile, pushes live updates to
    /// running CEF tabs, and recomputes the consistency audit score.
    pub fn update_fingerprint_surface_patch(
        &mut self,
        patch: UpdateFingerprintProfilePatch,
        ok_msg_zh: &str,
        ok_msg_en: &str,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.language_id.starts_with("zh");
        self.sync_runtime_chromium_major();
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        match mgr.update_profile(&pid, patch) {
            Ok(updated) => {
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                if let Ok(report) = mgr.audit_profile(&pid, None, None) {
                    self.fingerprint.set_profile_audit(&pid, report);
                }
                self.push_live_fingerprint_update(&pid, &updated.spec);
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh { ok_msg_zh } else { ok_msg_en }.to_string(),
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Settings,
                });
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((
                    true,
                    if is_zh {
                        format!("更新指纹配置失败：{err}")
                    } else {
                        format!("Failed updating profile: {err}")
                    },
                ));
            }
        }
        cx.notify();
    }

    fn push_live_fingerprint_update(
        &self,
        profile_id: &str,
        spec: &browser_policy::FingerprintProfileSpec,
    ) {
        if let Some(ref pool) = self.cef_host_pool {
            pool.update_profile_fingerprint(profile_id, spec);
        }
        for tid in self.cef_host.tab_ids_for_profile(profile_id) {
            self.cef_host.update_tab_fingerprint(tid, spec.clone());
        }
    }

    /// Executes the Layer 0 consistency auditor on `profile_id` (or currently selected profile).
    pub fn run_fingerprint_audit(&mut self, profile_id: Option<String>, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        self.sync_runtime_chromium_major();
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let target_id = profile_id
            .or_else(|| self.fingerprint.selected_profile_id.clone())
            .or_else(|| {
                (self.active_profile_id != "default").then(|| self.active_profile_id.clone())
            });
        let Some(pid) = target_id else {
            self.fingerprint.status_banner = Some((
                true,
                if is_zh {
                    "请先创建或选择一个指纹环境以运行自检。".to_string()
                } else {
                    "Create or select a fingerprint profile first to run an audit.".to_string()
                },
            ));
            cx.notify();
            return;
        };
        match mgr.audit_profile(&pid, None, None) {
            Ok(report) => {
                let score = report.score;
                let findings_count = report.findings.len();
                let _ = self.fingerprint.select_profile(&pid);
                self.fingerprint.set_profile_audit(&pid, report);
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        format!("一致性自检完成：{score}/100（{findings_count} 项提示）。")
                    } else {
                        format!("Audit complete: {score}/100 ({findings_count} findings).")
                    },
                ));
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    /// 1-click Auto-Fix: synchronizes Chromium major version and aligns timezone/locale/geo with
    /// the last probed exit IP (if present), then refreshes the consistency audit.
    pub fn auto_fix_selected_fingerprint_profile(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        self.sync_runtime_chromium_major();
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let existing_geo = mgr
            .get_profile(&pid)
            .ok()
            .and_then(|r| r.last_exit_geo);
        let existing_latency = mgr
            .get_profile(&pid)
            .ok()
            .and_then(|r| r.last_proxy_latency_ms);

        match mgr.record_exit_geo_and_audit(&pid, existing_geo, existing_latency, true) {
            Ok((updated, report)) => {
                let score = report.score;
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                self.fingerprint.set_profile_audit(&pid, report);
                self.push_live_fingerprint_update(&pid, &updated.spec);
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        format!("已自动同步内核版本并对齐地理时区，当前得分 {score}/100。")
                    } else {
                        format!("Synced Chromium major & aligned geo/locale. Score: {score}/100.")
                    },
                ));
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    /// Rotates the selected profile's deterministic 256-bit OS-CSPRNG noise seed.
    pub fn regenerate_fingerprint_seed(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        match mgr.regenerate_seed(&pid) {
            Ok(updated) => {
                let short = short_seed_preview(&updated.spec.noise_seed_hex);
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                if let Ok(report) = mgr.audit_profile(&pid, None, None) {
                    self.fingerprint.set_profile_audit(&pid, report);
                }
                self.push_live_fingerprint_update(&pid, &updated.spec);
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        format!("已重置 256-bit 噪声种子（{short}）。")
                    } else {
                        format!("Regenerated 256-bit noise seed ({short}).")
                    },
                ));
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    /// Clones the selected profile with a fresh 256-bit seed and isolated storage directory.
    pub fn clone_fingerprint_profile(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let clone_name = self.fingerprint.selected_profile().map(|p| {
            if is_zh {
                format!("{} 副本", p.name)
            } else {
                format!("{} Copy", p.name)
            }
        });
        match mgr.clone_profile(&pid, clone_name, true) {
            Ok(cloned) => {
                let new_id = cloned.spec.profile_id.clone();
                let new_name = cloned.spec.name.clone();
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&new_id);
                if let Ok(report) = mgr.audit_profile(&new_id, None, None) {
                    self.fingerprint.set_profile_audit(&new_id, report);
                }
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        format!("已克隆独立环境「{new_name}」（已生成全新随机种子）。")
                    } else {
                        format!("Cloned profile \"{new_name}\" with a fresh seed.")
                    },
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Settings,
                });
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    /// Deletes a fingerprint profile, stopping its proxy bridge and pooled CEF host cleanly.
    pub fn delete_fingerprint_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let pid = profile_id.trim().to_string();
        if pid.is_empty() {
            return;
        }
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        self.proxy_bridges.stop_bridge(&pid);
        self.cef_host.set_profile_proxy(&pid, None);
        if let Some(ref pool) = self.cef_host_pool {
            pool.shutdown_profile(&pid);
        }
        match mgr.delete_profile(&pid, true) {
            Ok(_) => {
                self.fingerprint.confirm_delete_id = None;
                self.synced_local_storage_by_profile.remove(&pid);
                self.hydrated_local_storage_origins_by_profile.remove(&pid);
                if self.active_profile_id == pid {
                    self.switch_to_fingerprint_profile("default", cx);
                }
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                self.fingerprint.status_banner = Some((
                    false,
                    if is_zh {
                        "已删除该指纹环境及其代理凭据。".to_string()
                    } else {
                        "Deleted fingerprint profile and its Vault proxy credentials.".to_string()
                    },
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.emit(BrowserWorkspaceEvent::FingerprintProfileDeleted { profile_id: pid });
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    /// Toggles whether Fabushi Bots / AI agents can discover and launch tabs in the selected profile.
    pub fn toggle_fingerprint_bot_access(&mut self, cx: &mut Context<Self>) {
        let next = !self.fingerprint.bot_accessible;
        self.fingerprint.bot_accessible = next;
        let patch = UpdateFingerprintProfilePatch {
            bot_accessible: Some(next),
            ..Default::default()
        };
        if next {
            self.update_fingerprint_surface_patch(
                patch,
                "已允许 Bot / AI 识别与调用此环境。",
                "Enabled Bot / AI discovery & access for this profile.",
                cx,
            );
        } else {
            self.update_fingerprint_surface_patch(
                patch,
                "已限制仅手动使用（对 Bot / AI 不可见）。",
                "Restricted profile to manual use only (hidden from Bots/AI).",
                cx,
            );
        }
    }

    /// Binds or unbinds the currently active `TaskSpace` to the selected fingerprint profile.
    pub fn toggle_bind_active_space_to_selected_profile(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let space_id = self.task_spaces.active_space_id.clone();
        let already_bound = self
            .fingerprint
            .selected_profile()
            .is_some_and(|p| p.bound_space_ids.iter().any(|s| s == &space_id));
        let res = if already_bound {
            mgr.unbind_space(&pid, &space_id)
        } else {
            mgr.bind_space(&pid, &space_id)
        };
        match res {
            Ok(rec) => {
                let _ = self
                    .fingerprint
                    .sync_from_manager(&mgr, &self.active_profile_id);
                let _ = self.fingerprint.select_profile(&pid);
                if already_bound {
                    self.task_spaces.set_space_profile(&space_id, None, None, None);
                } else {
                    self.task_spaces.set_space_profile(
                        &space_id,
                        Some(rec.spec.profile_id.clone()),
                        Some(rec.spec.name.clone()),
                        Some(rec.color_hue % 360),
                    );
                }
                self.fingerprint.status_banner = Some((
                    false,
                    if already_bound {
                        if is_zh {
                            "已解绑当前任务空间。".to_string()
                        } else {
                            "Unbound active TaskSpace.".to_string()
                        }
                    } else if is_zh {
                        "已将当前任务空间绑定至此指纹环境。".to_string()
                    } else {
                        "Bound active TaskSpace to this fingerprint profile.".to_string()
                    },
                ));
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            Err(err) => {
                self.fingerprint.status_banner = Some((true, err.to_string()));
            }
        }
        cx.notify();
    }

    pub fn copy_selected_fingerprint_seed(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let seed = self.fingerprint.seed_draft.trim().to_string();
        if seed.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(seed));
        self.fingerprint.status_banner = Some((
            false,
            if is_zh {
                "已复制完整 256-bit 种子到剪贴板。".to_string()
            } else {
                "Copied full 256-bit seed to clipboard.".to_string()
            },
        ));
        cx.notify();
    }

    /// Updates `WebGlSpec.noise_mode` on the selected fingerprint profile without altering its
    /// hardware vendor/renderer identity.
    pub fn set_selected_fingerprint_webgl_noise(
        &mut self,
        mode: NoiseMode,
        cx: &mut Context<Self>,
    ) {
        let Some(pid) = self.fingerprint.selected_profile_id.clone() else {
            return;
        };
        let Some(mgr) = self.fingerprint_manager.clone() else {
            return;
        };
        let Ok(rec) = mgr.get_profile(&pid) else {
            return;
        };
        let mut webgl = rec.spec.webgl.clone();
        webgl.noise_mode = mode;
        self.update_fingerprint_surface_patch(
            UpdateFingerprintProfilePatch {
                webgl: Some(webgl),
                ..Default::default()
            },
            if mode == NoiseMode::ConsistentNoise {
                "已启用 WebGL 稳定一致性噪声。"
            } else {
                "已关闭 WebGL 噪声。"
            },
            if mode == NoiseMode::ConsistentNoise {
                "Enabled consistent WebGL noise."
            } else {
                "Turned off WebGL noise."
            },
            cx,
        );
    }

    // ========================================================================
    // 1. Address Bar Profile Pill (`#browser-profile-pill`)
    // ========================================================================

    /// Renders the always-accessible Fingerprint Profile selector pill in the browser toolbar:
    /// `[7px hue dot | Profile Name | OS · Country/Direct | live proxy dot | score badge | ▾]`.
    pub(crate) fn render_fingerprint_profile_pill(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_fp = self.fingerprint.active_profile();
        let active_tab = self.session.active_tab();
        let is_open = self.fingerprint.switcher_popover_open;

        let dot_color = active_fp
            .map(|p| browser_profile_hue_color(p.color_hue, ob))
            .or_else(|| {
                active_tab
                    .and_then(|t| t.profile_hue)
                    .map(|h| browser_profile_hue_color(h, ob))
            })
            .unwrap_or_else(|| ob.accent());

        let profile_name = active_fp
            .map(|p| p.name.clone())
            .unwrap_or_else(|| {
                if self.active_profile_id == "default" {
                    if is_zh { "默认环境" } else { "Default" }.to_string()
                } else {
                    self.active_profile_id.clone()
                }
            });

        let os_geo_label = active_fp
            .map(|p| p.pill_os_geo_summary(is_zh))
            .unwrap_or_else(|| if is_zh { "标准 · 直连" } else { "Standard · Direct" }.to_string());

        let proxy_dot_hex = active_fp.map(|p| p.effective_proxy_dot_rgb());
        let score_opt = active_fp.and_then(|p| p.audit_score);

        div()
            .id("browser-profile-pill")
            .h(px(26.0))
            .px(px(9.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(if is_open {
                ob.bg_control_active()
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(if is_open {
                ob.accent()
            } else if active_fp.is_some() {
                soft_rgba(dot_color, 0.45)
            } else {
                ob.border_hairline()
            })
            .hover(|s| s.bg(ob.bg_control_hover()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let next = !this.fingerprint.switcher_popover_open;
                    this.close_all_browser_popovers();
                    if next {
                        this.refresh_fingerprint_profiles(cx);
                    }
                    this.fingerprint.switcher_popover_open = next;
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            // 7px profile hue dot
            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().flex_shrink_0().bg(dot_color))
            // Profile name
            .child(
                div()
                    .max_w(px(92.0))
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(profile_name),
            )
            // OS · Country/Direct micro-pill
            .child(
                div()
                    .px(px(5.5))
                    .py(px(1.0))
                    .rounded_full()
                    .bg(ob.bg_surface_raised())
                    .text_size(px(10.0))
                    .text_color(ob.text_muted())
                    .child(os_geo_label),
            )
            // Live proxy status dot (when fingerprint profile active)
            .when_some(proxy_dot_hex, |row, hex| {
                row.child(div().w(px(6.0)).h(px(6.0)).rounded_full().flex_shrink_0().bg(rgb(hex)))
            })
            // Audit score micro-badge
            .when_some(score_opt, |row, score| {
                let s_rgb = score_badge_rgb(score);
                row.child(
                    div()
                        .px(px(5.0))
                        .py(px(0.5))
                        .rounded_full()
                        .bg(rgb_alpha(s_rgb, 0.16))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(s_rgb))
                        .child(score.to_string()),
                )
            })
            // Chevron down
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::ChevronDown,
                11.0,
                ob.text_muted(),
            ))
    }

    // ========================================================================
    // 2. Floating 310px Profile Switcher Popover (Deferred Stack)
    // ========================================================================

    pub(crate) fn render_fingerprint_switcher_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.fingerprint.switcher_popover_open {
            return None;
        }
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 34.0;
        let active_fp = self.fingerprint.active_profile();
        let is_default_active = self.active_profile_id == "default";

        // Active environment header card
        let header_block = {
            let dot_col = active_fp
                .map(|p| browser_profile_hue_color(p.color_hue, ob))
                .unwrap_or_else(|| ob.accent());
            let title = active_fp
                .map(|p| p.name.clone())
                .unwrap_or_else(|| if is_zh { "Fabushi 默认环境" } else { "Fabushi Default" }.to_string());
            let subtitle = active_fp
                .map(|p| {
                    let ip_txt = p
                        .last_exit_geo
                        .as_ref()
                        .and_then(|g| g.exit_ip.as_deref())
                        .unwrap_or(if p.is_proxied() {
                            &p.proxy_summary
                        } else if is_zh {
                            "直连"
                        } else {
                            "Direct"
                        });
                    format!("{} · {} · {}", p.os_badge, p.seed_short, ip_txt)
                })
                .unwrap_or_else(|| {
                    if is_zh {
                        "原生内核配置 · 直连网络".to_string()
                    } else {
                        "Native engine defaults · Direct network".to_string()
                    }
                });
            let score_opt = active_fp.and_then(|p| p.audit_score);

            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .border_b_1()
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
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(dot_col),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .child(subtitle),
                        ),
                )
                .when_some(score_opt, |hdr, score| {
                    let s_rgb = score_badge_rgb(score);
                    hdr.child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded_full()
                            .bg(rgb_alpha(s_rgb, 0.16))
                            .border_1()
                            .border_color(rgb_alpha(s_rgb, 0.35))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(s_rgb))
                            .child(format!("{score}/100")),
                    )
                })
        };

        // Switchable profile rows
        let mut list = div()
            .id("browser-fp-switcher-list")
            .w_full()
            .max_h(px(248.0))
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        // Built-in Default row
        list = list.child(
            div()
                .id("browser-fp-switch-default")
                .w_full()
                .px(px(8.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(if is_default_active {
                    ob.bg_control_active()
                } else {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                })
                .hover(|s| s.bg(ob.hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.switch_to_fingerprint_profile("default", cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .min_w(px(0.0))
                        .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(ob.accent()))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(if is_zh { "默认环境" } else { "Default" }),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh {
                                            "标准内核 · 直连"
                                        } else {
                                            "Standard · Direct"
                                        }),
                                ),
                        ),
                )
                .when(is_default_active, |row| {
                    row.child(openbot_browser_icon(
                        OpenBotBrowserIcon::Check,
                        13.0,
                        ob.accent_text(),
                    ))
                }),
        );

        // Persistent isolated fingerprint profiles
        for (idx, item) in self.fingerprint.profiles.iter().enumerate() {
            let is_active = self.active_profile_id == item.id;
            let pid_click = item.id.clone();
            let hue_col = browser_profile_hue_color(item.color_hue, ob);
            let proxy_dot = item.effective_proxy_dot_rgb();
            let has_bot_link = !item.bound_bot_ids.is_empty() || !item.bound_space_ids.is_empty();

            list = list.child(
                div()
                    .id(SharedString::from(format!("browser-fp-switch-row-{idx}")))
                    .w_full()
                    .px(px(8.0))
                    .py(px(7.0))
                    .rounded(px(7.0))
                    .bg(if is_active {
                        ob.bg_control_active()
                    } else {
                        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                    })
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.switch_to_fingerprint_profile(&pid_click, cx);
                            cx.stop_propagation();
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
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(hue_col),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.5))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_primary())
                                                    .child(item.name.clone()),
                                            )
                                            .when(has_bot_link, |r| {
                                                r.child(
                                                    div()
                                                        .px(px(4.5))
                                                        .py(px(0.5))
                                                        .rounded_full()
                                                        .bg(ob.accent_soft())
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.accent_text())
                                                        .child("Bot"),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .w(px(5.0))
                                                    .h(px(5.0))
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(rgb(proxy_dot)),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(10.5))
                                                    .text_color(ob.text_muted())
                                                    .child(item.pill_os_geo_summary(is_zh)),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .when_some(item.audit_score, |r, score| {
                                let sc_rgb = score_badge_rgb(score);
                                r.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded_full()
                                        .bg(rgb_alpha(sc_rgb, 0.14))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(sc_rgb))
                                        .child(score.to_string()),
                                )
                            })
                            .when(is_active, |r| {
                                r.child(openbot_browser_icon(
                                    OpenBotBrowserIcon::Check,
                                    13.0,
                                    ob.accent_text(),
                                ))
                            }),
                    ),
            );
        }

        if self.fingerprint.profiles.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .child(if is_zh {
                        "尚未创建独立指纹环境。点击下方「+ 新建环境」一键使用真实设备模板。"
                    } else {
                        "No fingerprint profiles yet. Click \"+ New Profile\" below to pick a curated device template."
                    }),
            );
        }

        // Footer bar: + New Profile | Run Audit | Studio
        let footer = div()
            .w_full()
            .px(px(8.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .id("browser-fp-pop-new")
                    .flex_1()
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_fingerprint_studio(
                                None,
                                FingerprintStudioSection::Presets,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .child(if is_zh { "+ 新建环境" } else { "+ New Profile" }),
            )
            .child(
                div()
                    .id("browser-fp-pop-audit")
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_secondary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            let active = (this.active_profile_id != "default")
                                .then(|| this.active_profile_id.clone());
                            this.open_fingerprint_studio(
                                active.as_deref(),
                                FingerprintStudioSection::Audit,
                                cx,
                            );
                            this.run_fingerprint_audit(active, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(if is_zh { "自检" } else { "Run Audit" }),
            )
            .child(
                div()
                    .id("browser-fp-pop-studio")
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_secondary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            let active = (this.active_profile_id != "default")
                                .then(|| this.active_profile_id.clone());
                            this.open_fingerprint_studio(
                                active.as_deref(),
                                FingerprintStudioSection::Presets,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .child(if is_zh { "工作台" } else { "Studio" }),
            );

        let card = div()
            .id("browser-fp-switcher-card")
            .w(px(312.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(header_block)
            .child(list)
            .child(footer);

        Some(
            deferred(
                div()
                    .id("browser-fp-switcher-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.fingerprint.switcher_popover_open = false;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .right(px(72.0))
                            .child(card),
                    ),
            )
            .with_priority(73)
            .into_any_element(),
        )
    }
}

// ============================================================================
// 3. Inspector Drawer Tab (`Fingerprint Studio` | `Cookies & Vault`)
// ============================================================================

/// Renders the `Profiles` (`BrowserInspectorTab::Session`) inspector body:
/// top segmented control between **Fingerprint Studio** (default) and **Cookies & Vault**
/// (cleanly delegating to `recorder_panel::render_session_tab`).
pub fn render_fingerprint_or_session_tab(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let subtab = ws.fingerprint.session_subtab;

    let segmented_bar = div()
        .w_full()
        .p(px(3.0))
        .rounded(px(8.0))
        .bg(ob.bg_control())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .gap(px(3.0))
        .child(
            div()
                .id("browser-session-subtab-studio")
                .flex_1()
                .h(px(26.0))
                .rounded(px(6.0))
                .bg(if subtab == SessionInspectorSubTab::FingerprintStudio {
                    ob.bg_surface()
                } else {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                })
                .border_1()
                .border_color(if subtab == SessionInspectorSubTab::FingerprintStudio {
                    ob.border_strong_hairline()
                } else {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if subtab == SessionInspectorSubTab::FingerprintStudio {
                    ob.text_primary()
                } else {
                    ob.text_muted()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.fingerprint.session_subtab = SessionInspectorSubTab::FingerprintStudio;
                        this.refresh_fingerprint_profiles(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(tr_str(lang, "指纹工作台", "Fingerprint Studio")),
        )
        .child(
            div()
                .id("browser-session-subtab-cookies")
                .flex_1()
                .h(px(26.0))
                .rounded(px(6.0))
                .bg(if subtab == SessionInspectorSubTab::CookiesAndVault {
                    ob.bg_surface()
                } else {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                })
                .border_1()
                .border_color(if subtab == SessionInspectorSubTab::CookiesAndVault {
                    ob.border_strong_hairline()
                } else {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if subtab == SessionInspectorSubTab::CookiesAndVault {
                    ob.text_primary()
                } else {
                    ob.text_muted()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.fingerprint.session_subtab = SessionInspectorSubTab::CookiesAndVault;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(tr_str(lang, "Cookies 与导入", "Cookies & Vault")),
        );

    let body: AnyElement = match subtab {
        SessionInspectorSubTab::CookiesAndVault => render_session_tab(ws, pal, lang, cx),
        SessionInspectorSubTab::FingerprintStudio => {
            render_fingerprint_studio_body(ws, pal, &ob, is_zh, cx)
        }
    };

    div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(segmented_bar)
        .child(body)
        .into_any_element()
}

fn render_fingerprint_studio_body(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    ob: &OpenBotPalette,
    is_zh: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let fp = &ws.fingerprint;
    let selected = fp.selected_profile();

    // Profile selector pills + New / Clone / Activate / Delete bar
    let selector_bar = {
        let mut pills = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.0));

        for (idx, item) in fp.profiles.iter().enumerate() {
            let is_sel = fp.selected_profile_id.as_deref() == Some(item.id.as_str());
            let is_act = ws.active_profile_id == item.id;
            let pid = item.id.clone();
            let hue_col = browser_profile_hue_color(item.color_hue, ob);

            pills = pills.child(
                div()
                    .id(SharedString::from(format!("fp-studio-prof-pill-{idx}")))
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded_full()
                    .bg(if is_sel {
                        ob.bg_control_active()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if is_sel {
                        ob.accent()
                    } else if is_act {
                        soft_rgba(hue_col, 0.55)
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
                        cx.listener(move |this, _, _, cx| {
                            if this.fingerprint.select_profile(&pid) {
                                this.run_fingerprint_audit(Some(pid.clone()), cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(hue_col))
                    .child(
                        div()
                            .max_w(px(96.0))
                            .truncate()
                            .text_size(px(11.0))
                            .font_weight(if is_sel {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(ob.text_primary())
                            .child(item.name.clone()),
                    )
                    .when(is_act, |el| {
                        el.child(
                            div()
                                .w(px(5.0))
                                .h(px(5.0))
                                .rounded_full()
                                .bg(rgb(FP_STATUS_GREEN_RGB)),
                        )
                    }),
            );
        }

        let mut actions = div().flex().flex_wrap().items_center().gap(px(5.0));
        actions = actions.child(studio_action_btn(
            "fp-studio-btn-new",
            if is_zh { "+ 新建" } else { "+ New" },
            true,
            false,
            ob,
            |this, cx| {
                this.create_fingerprint_profile_from_template("macos_15_m3_pro", None, cx);
            },
            cx,
        ));

        if let Some(sel) = selected {
            let sel_id = sel.id.clone();
            let is_active_now = ws.active_profile_id == sel.id;
            if !is_active_now {
                let activate_id = sel_id.clone();
                actions = actions.child(studio_action_btn(
                    "fp-studio-btn-activate",
                    if is_zh { "启用此环境" } else { "Activate" },
                    false,
                    false,
                    ob,
                    move |this, cx| {
                        this.switch_to_fingerprint_profile(&activate_id, cx);
                    },
                    cx,
                ));
            }
            actions = actions.child(studio_action_btn(
                "fp-studio-btn-clone",
                if is_zh { "克隆" } else { "Clone" },
                false,
                false,
                ob,
                |this, cx| {
                    this.clone_fingerprint_profile(cx);
                },
                cx,
            ));

            let confirming_del = fp.confirm_delete_id.as_deref() == Some(sel.id.as_str());
            let del_id = sel_id.clone();
            actions = actions.child(studio_action_btn(
                "fp-studio-btn-delete",
                if confirming_del {
                    if is_zh { "确认删除" } else { "Confirm?" }
                } else if is_zh {
                    "删除"
                } else {
                    "Delete"
                },
                false,
                true,
                ob,
                move |this, cx| {
                    if this.fingerprint.confirm_delete_id.as_deref() == Some(del_id.as_str()) {
                        this.delete_fingerprint_profile(&del_id, cx);
                    } else {
                        this.fingerprint.confirm_delete_id = Some(del_id.clone());
                        cx.notify();
                    }
                },
                cx,
            ));
        }

        studio_card(ob)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(studio_section_label(
                        if is_zh {
                            format!("隔离环境 ({})", fp.profiles.len())
                        } else {
                            format!("Profiles ({})", fp.profiles.len())
                        },
                        ob,
                    ))
                    .when_some(selected, |row, sel| {
                        row.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(if ws.active_profile_id == sel.id {
                                    rgb(FP_STATUS_GREEN_RGB)
                                } else {
                                    ob.text_muted()
                                })
                                .child(if ws.active_profile_id == sel.id {
                                    if is_zh { "● 当前运行中" } else { "● Active" }
                                } else if is_zh {
                                    "未激活"
                                } else {
                                    "Inactive"
                                }),
                        )
                    }),
            )
            .when(!fp.profiles.is_empty(), |card| card.child(pills))
            .child(actions)
    };

    // 4 crisp Studio sub-tabs: Presets | Proxy | Surface | Audit
    let sub_sections: &[(FingerprintStudioSection, &str, &str)] = &[
        (FingerprintStudioSection::Presets, "模板", "Presets"),
        (FingerprintStudioSection::Proxy, "代理", "Proxy"),
        (FingerprintStudioSection::Surface, "指纹", "Surface"),
        (FingerprintStudioSection::Audit, "自检", "Audit"),
    ];
    let section_tabs = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(4.0))
        .children(sub_sections.iter().map(|(sec, zh, en)| {
            let is_cur = fp.studio_section == *sec;
            let target_sec = *sec;
            let label = if is_zh { *zh } else { *en };
            div()
                .id(SharedString::from(format!("fp-studio-sec-{en}")))
                .flex_1()
                .h(px(26.0))
                .rounded(px(7.0))
                .bg(if is_cur {
                    ob.accent_soft()
                } else {
                    ob.bg_control()
                })
                .border_1()
                .border_color(if is_cur {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .font_weight(if is_cur {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_cur {
                    ob.accent_text()
                } else {
                    ob.text_secondary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.fingerprint.studio_section = target_sec;
                        if target_sec == FingerprintStudioSection::Audit
                            && this.fingerprint.last_audit.is_none()
                        {
                            this.run_fingerprint_audit(None, cx);
                        } else {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(label)
        }));

    let section_content: AnyElement = match fp.studio_section {
        FingerprintStudioSection::Presets => {
            render_presets_section(ws, selected, pal, ob, is_zh, cx)
        }
        FingerprintStudioSection::Proxy => render_proxy_section(ws, selected, pal, ob, is_zh, cx),
        FingerprintStudioSection::Surface => {
            render_surface_section(ws, selected, pal, ob, is_zh, cx)
        }
        FingerprintStudioSection::Audit => render_audit_section(ws, selected, ob, is_zh, cx),
    };

    div()
        .id("browser-fp-studio-scroll")
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .when_some(fp.status_banner.clone(), |col, (is_err, msg)| {
            let tone = if is_err {
                FP_STATUS_RED_RGB
            } else {
                FP_STATUS_GREEN_RGB
            };
            col.child(
                div()
                    .w_full()
                    .px(px(9.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb_alpha(tone, 0.14))
                    .border_1()
                    .border_color(rgb_alpha(tone, 0.32))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.0))
                            .text_color(rgb(tone))
                            .child(msg),
                    )
                    .child(
                        div()
                            .id("fp-studio-banner-dismiss")
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.fingerprint.status_banner = None;
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                11.0,
                                rgb(tone),
                            )),
                    ),
            )
        })
        .child(selector_bar)
        .child(section_tabs)
        .child(section_content)
        .into_any_element()
}

// ============================================================================
// Sub-Section A: Presets (Identity + Seed + Bot/AI Access + 2-Col Device Cards)
// ============================================================================

fn render_presets_section(
    ws: &BrowserWorkspace,
    selected: Option<&FingerprintProfileUiItem>,
    pal: TdesktopThemePalette,
    ob: &OpenBotPalette,
    is_zh: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let fp = &ws.fingerprint;
    let mut col = div().w_full().flex().flex_col().gap(px(8.0));

    // Identity + Seed + Bot/AI Access Card (when a profile is selected)
    if let Some(sel) = selected {
        let active_space_id = ws.task_spaces.active_space_id.clone();
        let space_bound = sel.bound_space_ids.iter().any(|s| s == &active_space_id);

        col = col.child(
            studio_card(ob)
                .child(studio_section_label(
                    if is_zh { "环境名称与 256-bit 种子" } else { "Identity & 256-bit Seed" },
                    ob,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div().flex_1().min_w(px(0.0)).child(fp_input_box(
                                "fp-name-input",
                                &fp.name_draft,
                                if is_zh { "环境名称" } else { "Profile name" },
                                ActiveBrowserInput::FpProfileName,
                                &ws.active_input,
                                false,
                                pal,
                                ob,
                                cx,
                            )),
                        )
                        .child(studio_action_btn(
                            "fp-save-name-btn",
                            if is_zh { "保存" } else { "Save" },
                            false,
                            false,
                            ob,
                            |this, cx| this.save_fingerprint_identity(cx),
                            cx,
                        )),
                )
                // Color hue swatch picker
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .children(FINGERPRINT_HUE_SWATCHES.iter().enumerate().map(|(i, &hue)| {
                            let is_cur = fp.color_hue_draft % 360 == hue % 360;
                            let sw_col = browser_profile_hue_color(hue, ob);
                            div()
                                .id(SharedString::from(format!("fp-hue-swatch-{i}")))
                                .w(px(18.0))
                                .h(px(18.0))
                                .rounded_full()
                                .bg(sw_col)
                                .border_2()
                                .border_color(if is_cur {
                                    ob.text_primary()
                                } else {
                                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                                })
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.set_fingerprint_color_hue(hue, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                        })),
                )
                // Deterministic 256-bit seed row
                .child(
                    div()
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
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh {
                                            "稳定噪声种子 (SHA-256)"
                                        } else {
                                            "Deterministic Seed (256-bit)"
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(sel.seed_short.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(studio_pill_btn(
                                    "fp-copy-seed-btn",
                                    if is_zh { "复制" } else { "Copy" },
                                    false,
                                    ob,
                                    |this, cx| this.copy_selected_fingerprint_seed(cx),
                                    cx,
                                ))
                                .child(studio_pill_btn(
                                    "fp-regen-seed-btn",
                                    if is_zh { "重置种子" } else { "Regenerate" },
                                    false,
                                    ob,
                                    |this, cx| this.regenerate_fingerprint_seed(cx),
                                    cx,
                                )),
                        ),
                ),
        );

        // Bot / AI Access & Space Binding card
        col = col.child(
            studio_card(ob)
                .child(
                    div()
                        .w_full()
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
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(if is_zh {
                                            "允许 Bot/AI 识别与调用"
                                        } else {
                                            "Allow Bot/AI Access"
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh {
                                            "开启后，Fabushi 助手可按环境 ID 隔离多账号浏览。"
                                        } else {
                                            "Lets Fabushi agents discover and launch tabs in this isolated profile."
                                        }),
                                ),
                        )
                        .child(studio_pill_btn(
                            "fp-bot-access-toggle",
                            if fp.bot_accessible {
                                if is_zh { "已允许" } else { "Enabled" }
                            } else if is_zh {
                                "仅手动"
                            } else {
                                "Manual"
                            },
                            fp.bot_accessible,
                            ob,
                            |this, cx| this.toggle_fingerprint_bot_access(cx),
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .when(sel.e2ee_synced, |r| {
                                    r.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                                            .child(if is_zh { "E2EE 已同步" } else { "E2EE Synced" }),
                                    )
                                })
                                .children(sel.bound_bot_ids.iter().map(|bid| {
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(ob.accent_soft())
                                        .text_size(px(10.0))
                                        .text_color(ob.accent_text())
                                        .child(format!("Bot: {bid}"))
                                }))
                                .children(sel.bound_space_ids.iter().map(|sid| {
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(ob.bg_control())
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(10.0))
                                        .text_color(ob.text_secondary())
                                        .child(format!("Space: {sid}"))
                                })),
                        )
                        .child(studio_pill_btn(
                            "fp-bind-active-space-btn",
                            if space_bound {
                                if is_zh { "解绑当前空间" } else { "Unbind Space" }
                            } else if is_zh {
                                "绑定当前空间"
                            } else {
                                "Bind Active Space"
                            },
                            space_bound,
                            ob,
                            |this, cx| this.toggle_bind_active_space_to_selected_profile(cx),
                            cx,
                        )),
                ),
        );
    }

    // 2-Column Curated Real-Device Template Cards
    let mut rows_col = div().w_full().flex().flex_col().gap(px(6.0));
    let mut chunk_idx = 0usize;
    for pair in fp.templates.chunks(2) {
        let mut row = div().w_full().flex().gap(px(6.0));
        for tpl in pair {
            let is_cur_tpl = selected.is_some_and(|s| s.template_id == tpl.id);
            let tpl_id = tpl.id.clone();
            let badge = os_badge_for_template(&tpl.id, tpl.os_family);
            let spec_line = format!(
                "{}×{} · {}c",
                tpl.screen_width, tpl.screen_height, tpl.hardware_concurrency
            );

            row = row.child(
                div()
                    .id(SharedString::from(format!("fp-tpl-card-{chunk_idx}-{}", tpl.id)))
                    .flex_1()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(if is_cur_tpl {
                        ob.accent_soft()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if is_cur_tpl {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(4.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.create_fingerprint_profile_from_template(&tpl_id, None, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.accent_text())
                                    .child(if is_zh { "+ 创建" } else { "+ New" }),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.0))
                            .text_color(ob.text_muted())
                            .child(spec_line),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(9.5))
                            .text_color(ob.text_dim())
                            .child(tpl.webgl_unmasked_renderer.clone()),
                    ),
            );
        }
        if pair.len() == 1 {
            row = row.child(div().flex_1());
        }
        rows_col = rows_col.child(row);
        chunk_idx += 1;
    }

    col = col.child(
        studio_card(ob)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(studio_section_label(
                        if is_zh {
                            "精选真实设备模板（一键创建）"
                        } else {
                            "Curated Real-Device Templates (1-Click Create)"
                        },
                        ob,
                    ))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(ob.text_dim())
                            .child(format!("{}", fp.templates.len())),
                    ),
            )
            .child(rows_col),
    );

    col.into_any_element()
}

// ============================================================================
// Sub-Section B: Proxy (Protocol + Host/Port + Vault-Masked Creds + Live Probe)
// ============================================================================

fn render_proxy_section(
    ws: &BrowserWorkspace,
    selected: Option<&FingerprintProfileUiItem>,
    pal: TdesktopThemePalette,
    ob: &OpenBotPalette,
    is_zh: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let Some(sel) = selected else {
        return render_empty_selection_hint(ob, is_zh).into_any_element();
    };
    let fp = &ws.fingerprint;
    let is_proxied = fp.proxy_protocol != ProxyProtocol::Direct;

    let protocols = [
        ProxyProtocol::Direct,
        ProxyProtocol::Http,
        ProxyProtocol::Https,
        ProxyProtocol::Socks5,
    ];
    let proto_bar = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(4.0))
        .children(protocols.iter().map(|&proto| {
            let is_cur = fp.proxy_protocol == proto;
            studio_pill_btn(
                SharedString::from(format!("fp-proxy-proto-{}", proto.as_str())),
                proxy_protocol_label(proto, is_zh),
                is_cur,
                ob,
                move |this, cx| {
                    this.fingerprint.proxy_protocol = proto;
                    cx.notify();
                },
                cx,
            )
            .flex_1()
        }));

    let health_dot = fp.proxy_test_status.status_dot_rgb();
    let health_summary = match &fp.proxy_test_status {
        ProxyHealthUi::Direct => if is_zh {
            "当前直连（未配置独立出口代理）".to_string()
        } else {
            "Direct connection (no dedicated proxy)".to_string()
        },
        ProxyHealthUi::Checking => if is_zh {
            "正在连通性探测与出口地理识别…".to_string()
        } else {
            "Testing tunnel connectivity & exit geo…".to_string()
        },
        ProxyHealthUi::Connected {
            latency_ms,
            exit_ip,
            country,
        } => {
            let cc = country.as_deref().unwrap_or("—");
            let ip = exit_ip.as_deref().unwrap_or("—");
            if is_zh {
                format!("已连通 · {cc} · {ip} · {latency_ms}ms")
            } else {
                format!("Connected · {cc} · {ip} · {latency_ms}ms")
            }
        }
        ProxyHealthUi::Error(err) => err.clone(),
    };

    let pass_placeholder = if sel.proxy_has_credentials {
        if is_zh {
            "••••••（已加密存 Vault，留空保持）"
        } else {
            "•••••• (stored in Vault; blank keeps)"
        }
    } else if is_zh {
        "代理密码（可选，加密存储）"
    } else {
        "Password (optional, Vault-sealed)"
    };

    studio_card(ob)
        .child(studio_section_label(
            if is_zh { "每环境独立代理隧道" } else { "Per-Profile Proxy Tunnel" },
            ob,
        ))
        .child(proto_bar)
        .when(is_proxied, |card| {
            card.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh { "代理主机" } else { "Host" }),
                            )
                            .child(fp_input_box(
                                "fp-proxy-host-input",
                                &fp.proxy_host_draft,
                                "proxy.example.com",
                                ActiveBrowserInput::FpProxyHost,
                                &ws.active_input,
                                false,
                                pal,
                                ob,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh { "端口" } else { "Port" }),
                            )
                            .child(fp_input_box(
                                "fp-proxy-port-input",
                                &fp.proxy_port_draft,
                                "1080",
                                ActiveBrowserInput::FpProxyPort,
                                &ws.active_input,
                                false,
                                pal,
                                ob,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh { "认证凭据" } else { "Authentication" }),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(openbot_browser_icon(
                                        OpenBotBrowserIcon::Lock,
                                        10.0,
                                        rgb(FP_STATUS_GREEN_RGB),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                                            .child(if is_zh {
                                                "OS Keyring / Vault 加密"
                                            } else {
                                                "Vault-Backed"
                                            }),
                                    ),
                            ),
                    )
                    .child(fp_input_box(
                        "fp-proxy-user-input",
                        &fp.proxy_user_draft,
                        if is_zh { "用户名（可选）" } else { "Username (optional)" },
                        ActiveBrowserInput::FpProxyUser,
                        &ws.active_input,
                        false,
                        pal,
                        ob,
                        cx,
                    ))
                    // CRITICAL SECURITY: masked = true renders `••••••`, NEVER plaintext!
                    .child(fp_input_box(
                        "fp-proxy-pass-input",
                        &fp.proxy_pass_draft,
                        pass_placeholder,
                        ActiveBrowserInput::FpProxyPass,
                        &ws.active_input,
                        true,
                        pal,
                        ob,
                        cx,
                    ))
                    .when(sel.proxy_has_credentials, |el| {
                        el.child(
                            div().flex().justify_end().child(studio_pill_btn(
                                "fp-clear-proxy-creds-btn",
                                if is_zh { "清除已存密码" } else { "Clear Stored Password" },
                                false,
                                ob,
                                |this, cx| this.clear_fingerprint_proxy_credentials(cx),
                                cx,
                            )),
                        )
                    }),
            )
            // Hardened Policy Badges: Fail-Closed & Remote DNS
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                            .child(if is_zh {
                                "✓ Fail-Closed 防直连泄漏"
                            } else {
                                "✓ Fail-Closed Enforced"
                            }),
                    )
                    .child(
                        div()
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                            .child(if is_zh {
                                "✓ 远程 DNS 解析"
                            } else {
                                "✓ Remote DNS"
                            }),
                    ),
            )
            // Auto-Align Timezone/Locale/Geo toggle
            .child(
                div()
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
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.0))
                            .text_color(ob.text_primary())
                            .child(if is_zh {
                                "探测出口后自动对齐时区/语言/定位"
                            } else {
                                "Auto-Align Timezone / Locale / Geo"
                            }),
                    )
                    .child(studio_pill_btn(
                        "fp-auto-align-geo-toggle",
                        if fp.auto_align_geo {
                            if is_zh { "开启" } else { "On" }
                        } else if is_zh {
                            "关闭"
                        } else {
                            "Off"
                        },
                        fp.auto_align_geo,
                        ob,
                        |this, cx| {
                            this.fingerprint.auto_align_geo = !this.fingerprint.auto_align_geo;
                            cx.notify();
                        },
                        cx,
                    )),
            )
        })
        // Live Proxy Health Readout
        .child(
            div()
                .w_full()
                .px(px(9.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(health_dot)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .child(health_summary),
                ),
        )
        // Save + Test actions
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    studio_action_btn(
                        "fp-save-proxy-btn",
                        if is_zh { "保存代理" } else { "Save Proxy" },
                        true,
                        false,
                        ob,
                        |this, cx| this.save_fingerprint_proxy(cx),
                        cx,
                    )
                    .flex_1(),
                )
                .child(
                    studio_action_btn(
                        "fp-test-proxy-btn",
                        if fp.proxy_testing {
                            if is_zh { "探测中…" } else { "Probing…" }
                        } else if is_zh {
                            "测试连接并探测出口"
                        } else {
                            "Test & Probe Exit IP"
                        },
                        false,
                        false,
                        ob,
                        |this, cx| {
                            if !this.fingerprint.proxy_testing {
                                let align = this.fingerprint.auto_align_geo;
                                this.test_fingerprint_proxy(align, cx);
                            }
                        },
                        cx,
                    )
                    .flex_1(),
                ),
        )
        .into_any_element()
}

// ============================================================================
// Sub-Section C: Surface (WebRTC + Noise Toggles + TZ/Locale + Hardware Card)
// ============================================================================

fn render_surface_section(
    ws: &BrowserWorkspace,
    selected: Option<&FingerprintProfileUiItem>,
    pal: TdesktopThemePalette,
    ob: &OpenBotPalette,
    is_zh: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let Some(sel) = selected else {
        return render_empty_selection_hint(ob, is_zh).into_any_element();
    };
    let fp = &ws.fingerprint;

    let webrtc_modes = [
        WebRtcPolicyMode::DisableNonProxiedUdp,
        WebRtcPolicyMode::ReplacePublicIp,
        WebRtcPolicyMode::Disabled,
    ];

    let noise_row = |id_prefix: &'static str,
                     title_zh: &'static str,
                     title_en: &'static str,
                     cur: NoiseMode,
                     make_patch: fn(NoiseMode) -> UpdateFingerprintProfilePatch,
                     cx: &mut Context<BrowserWorkspace>| {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_primary())
                    .child(if is_zh { title_zh } else { title_en }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(studio_pill_btn(
                        SharedString::from(format!("{id_prefix}-consistent")),
                        noise_mode_label(NoiseMode::ConsistentNoise, is_zh),
                        cur == NoiseMode::ConsistentNoise,
                        ob,
                        move |this, cx| {
                            this.update_fingerprint_surface_patch(
                                make_patch(NoiseMode::ConsistentNoise),
                                "已启用稳定一致性噪声。",
                                "Enabled consistent fingerprint noise.",
                                cx,
                            );
                        },
                        cx,
                    ))
                    .child(studio_pill_btn(
                        SharedString::from(format!("{id_prefix}-off")),
                        noise_mode_label(NoiseMode::Off, is_zh),
                        cur == NoiseMode::Off,
                        ob,
                        move |this, cx| {
                            this.update_fingerprint_surface_patch(
                                make_patch(NoiseMode::Off),
                                "已关闭该项噪声。",
                                "Turned off noise for this surface.",
                                cx,
                            );
                        },
                        cx,
                    )),
            )
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        // WebRTC Policy Card
        .child(
            studio_card(ob)
                .child(studio_section_label(
                    if is_zh { "WebRTC 防泄漏策略" } else { "WebRTC Leak Policy" },
                    ob,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .children(webrtc_modes.iter().map(|&mode| {
                            studio_pill_btn(
                                SharedString::from(format!(
                                    "fp-webrtc-{}",
                                    mode.chromium_policy_value()
                                )),
                                webrtc_mode_label(mode, is_zh),
                                sel.webrtc_mode == mode,
                                ob,
                                move |this, cx| {
                                    this.update_fingerprint_surface_patch(
                                        UpdateFingerprintProfilePatch {
                                            webrtc_mode: Some(mode),
                                            ..Default::default()
                                        },
                                        "已更新 WebRTC 防泄漏策略。",
                                        "Updated WebRTC leak policy.",
                                        cx,
                                    );
                                },
                                cx,
                            )
                        })),
                ),
        )
        // Noise Surface Card
        .child(
            studio_card(ob)
                .child(studio_section_label(
                    if is_zh {
                        "确定性防关联表面噪声"
                    } else {
                        "Deterministic Anti-Fingerprint Noise"
                    },
                    ob,
                ))
                .child(noise_row(
                    "fp-noise-canvas",
                    "Canvas 噪声",
                    "Canvas Noise",
                    sel.canvas_mode,
                    |m| UpdateFingerprintProfilePatch {
                        canvas_mode: Some(m),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_primary())
                                .child(if is_zh { "WebGL 噪声" } else { "WebGL Noise" }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(studio_pill_btn(
                                    "fp-noise-webgl-consistent",
                                    noise_mode_label(NoiseMode::ConsistentNoise, is_zh),
                                    sel.webgl_mode == NoiseMode::ConsistentNoise,
                                    ob,
                                    |this, cx| {
                                        this.set_selected_fingerprint_webgl_noise(
                                            NoiseMode::ConsistentNoise,
                                            cx,
                                        );
                                    },
                                    cx,
                                ))
                                .child(studio_pill_btn(
                                    "fp-noise-webgl-off",
                                    noise_mode_label(NoiseMode::Off, is_zh),
                                    sel.webgl_mode == NoiseMode::Off,
                                    ob,
                                    |this, cx| {
                                        this.set_selected_fingerprint_webgl_noise(
                                            NoiseMode::Off,
                                            cx,
                                        );
                                    },
                                    cx,
                                )),
                        ),
                )
                .child(noise_row(
                    "fp-noise-audio",
                    "AudioContext 噪声",
                    "Audio Noise",
                    sel.audio_mode,
                    |m| UpdateFingerprintProfilePatch {
                        audio_mode: Some(m),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(noise_row(
                    "fp-noise-rects",
                    "ClientRects 噪声",
                    "ClientRects Noise",
                    sel.client_rects_mode,
                    |m| UpdateFingerprintProfilePatch {
                        client_rects_mode: Some(m),
                        ..Default::default()
                    },
                    cx,
                ))
                .child(noise_row(
                    "fp-noise-fonts",
                    "字体测量噪声",
                    "Font Measure Noise",
                    sel.font_mode,
                    |m| UpdateFingerprintProfilePatch {
                        font_measure_noise: Some(m),
                        ..Default::default()
                    },
                    cx,
                )),
        )
        // Timezone, Locale & Notes Card
        .child(
            studio_card(ob)
                .child(studio_section_label(
                    if is_zh { "时区、语言与备注" } else { "Timezone, Locale & Notes" },
                    ob,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh { "时区 (IANA)" } else { "Timezone" }),
                                )
                                .child(fp_input_box(
                                    "fp-tz-input",
                                    &fp.timezone_draft,
                                    "America/Los_Angeles",
                                    ActiveBrowserInput::FpTimezone,
                                    &ws.active_input,
                                    false,
                                    pal,
                                    ob,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .w(px(104.0))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh { "语言" } else { "Locale" }),
                                )
                                .child(fp_input_box(
                                    "fp-locale-input",
                                    &fp.locale_draft,
                                    "en-US",
                                    ActiveBrowserInput::FpLocale,
                                    &ws.active_input,
                                    false,
                                    pal,
                                    ob,
                                    cx,
                                )),
                        ),
                )
                .child(fp_input_box(
                    "fp-notes-input",
                    &fp.notes_draft,
                    if is_zh {
                        "账号备注（如：美区商店 / 社媒运营）"
                    } else {
                        "Notes (e.g. US Store / Marketing)"
                    },
                    ActiveBrowserInput::FpNotes,
                    &ws.active_input,
                    false,
                    pal,
                    ob,
                    cx,
                ))
                .child(studio_action_btn(
                    "fp-save-surface-btn",
                    if is_zh { "保存时区与备注" } else { "Save Surface Settings" },
                    true,
                    false,
                    ob,
                    |this, cx| this.save_fingerprint_surface(cx),
                    cx,
                )),
        )
        // Read-Only WebGL / Screen / Hardware Summary Card
        .child(
            studio_card(ob)
                .child(studio_section_label(
                    if is_zh {
                        "硬件、屏幕与 WebGL 摘要"
                    } else {
                        "Hardware, Screen & WebGL Summary"
                    },
                    ob,
                ))
                .child(kv_summary_row(
                    if is_zh { "设备与内核" } else { "OS / Chromium" },
                    format!("{} · Chrome/{}", sel.os_badge, sel.chromium_major),
                    ob,
                ))
                .child(kv_summary_row(
                    if is_zh { "屏幕与硬件" } else { "Screen / HW" },
                    format!("{} · {}", sel.screen_summary, sel.hardware_summary),
                    ob,
                ))
                .child(kv_summary_row(
                    "WebGL",
                    sel.webgl_renderer_summary.clone(),
                    ob,
                ))
                .child(kv_summary_row(
                    if is_zh { "字体包" } else { "Font Pack" },
                    sel.font_pack.clone(),
                    ob,
                )),
        )
        .into_any_element()
}

fn kv_summary_row(label: &str, value: String, ob: &OpenBotPalette) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(ob.text_muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_right()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_secondary())
                .child(value),
        )
}

// ============================================================================
// Sub-Section D: Consistency Audit (0–100 Score + Grade + Exit Geo + Findings)
// ============================================================================

fn render_audit_section(
    ws: &BrowserWorkspace,
    selected: Option<&FingerprintProfileUiItem>,
    ob: &OpenBotPalette,
    is_zh: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let Some(sel) = selected else {
        return render_empty_selection_hint(ob, is_zh).into_any_element();
    };
    let report_opt = ws.fingerprint.last_audit.as_ref();
    let score = report_opt
        .map(|r| r.score)
        .or(sel.audit_score)
        .unwrap_or(100);
    let score_rgb = score_badge_rgb(score);
    let grade_opt = report_opt.map(|r| r.grade).or(sel.audit_grade);

    let mut col = div().w_full().flex().flex_col().gap(px(8.0));

    // Score Hero Card
    col = col.child(
        studio_card(ob)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(52.0))
                                    .h(px(52.0))
                                    .rounded_full()
                                    .bg(rgb_alpha(score_rgb, 0.14))
                                    .border_2()
                                    .border_color(rgb(score_rgb))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(18.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(score_rgb))
                                    .child(score.to_string()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(if is_zh {
                                                "指纹一致性评分"
                                            } else {
                                                "Consistency Score"
                                            }),
                                    )
                                    .when_some(grade_opt, |gcol, grade| {
                                        let g_rgb = grade_badge_rgb(grade);
                                        gcol.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(rgb_alpha(g_rgb, 0.14))
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(g_rgb))
                                                .child(grade_label(grade, is_zh)),
                                        )
                                    }),
                            ),
                    )
                    .child(studio_action_btn(
                        "fp-run-audit-btn",
                        if is_zh { "运行全面自检" } else { "Run Full Audit" },
                        true,
                        false,
                        ob,
                        |this, cx| this.run_fingerprint_audit(None, cx),
                        cx,
                    )),
            )
            // Live Exit Geo vs Profile comparison row
            .child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(kv_summary_row(
                        if is_zh { "环境时区 / 语言" } else { "Profile TZ / Locale" },
                        format!("{} · {}", sel.timezone, sel.locale),
                        ob,
                    ))
                    .child(kv_summary_row(
                        if is_zh { "代理出口地理" } else { "Exit IP Geo" },
                        match sel.last_exit_geo.as_ref() {
                            Some(g) => format!(
                                "{} · {} · {}",
                                g.country_code.as_deref().unwrap_or("—"),
                                g.timezone.as_deref().unwrap_or("—"),
                                g.exit_ip.as_deref().unwrap_or("—")
                            ),
                            None => if is_zh {
                                "尚未探测（可在代理页探测）".to_string()
                            } else {
                                "Not probed yet (test in Proxy tab)".to_string()
                            },
                        },
                        ob,
                    )),
            )
            // 1-Click Auto-Fix helper
            .child(studio_action_btn(
                "fp-autofix-btn",
                if is_zh {
                    "一键同步 Chromium 主版本并对齐地理时区"
                } else {
                    "Auto-Sync Chromium Major & Align Geo"
                },
                false,
                false,
                ob,
                |this, cx| this.auto_fix_selected_fingerprint_profile(cx),
                cx,
            )),
    );

    // Findings List
    let mut findings_card = studio_card(ob).child(studio_section_label(
        if is_zh { "一致性检查项" } else { "Audit Findings" },
        ob,
    ));

    if let Some(report) = report_opt {
        if report.findings.is_empty() {
            findings_card = findings_card.child(
                div()
                    .w_full()
                    .px(px(9.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.12))
                    .border_1()
                    .border_color(rgb_alpha(FP_STATUS_GREEN_RGB, 0.30))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Check,
                        14.0,
                        rgb(FP_STATUS_GREEN_RGB),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                            .child(if is_zh {
                                "全部 UA / Client Hints / WebGL / 字体 / 时区与代理策略均一致通过！"
                            } else {
                                "All UA, Client Hints, WebGL, fonts, timezone & proxy invariants passed cleanly!"
                            }),
                    ),
            );
        } else {
            for (idx, f) in report.findings.iter().enumerate() {
                let sev_hex = severity_rgb(f.severity);
                findings_card = findings_card.child(
                    div()
                        .id(SharedString::from(format!("fp-audit-finding-{idx}")))
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(rgb_alpha(sev_hex, 0.32))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(rgb(sev_hex)),
                                )
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(0.5))
                                        .rounded_full()
                                        .bg(rgb_alpha(sev_hex, 0.16))
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(sev_hex))
                                        .child(severity_label(f.severity, is_zh)),
                                )
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(0.5))
                                        .rounded(px(4.0))
                                        .bg(ob.bg_surface_raised())
                                        .text_size(px(9.5))
                                        .text_color(ob.text_muted())
                                        .child(f.field.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_primary())
                                .child(f.message.clone()),
                        )
                        .when(!f.remediation.trim().is_empty(), |card| {
                            card.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh {
                                        format!("修复建议：{}", f.remediation)
                                    } else {
                                        format!("Fix: {}", f.remediation)
                                    }),
                            )
                        }),
                );
            }
        }
    } else {
        findings_card = findings_card.child(
            div()
                .text_size(px(11.0))
                .text_color(ob.text_muted())
                .child(if is_zh {
                    "点击上方「运行全面自检」以检验当前环境的防关联一致性。"
                } else {
                    "Click \"Run Full Audit\" above to verify fingerprint coherence."
                }),
        );
    }

    col.child(findings_card).into_any_element()
}

fn render_empty_selection_hint(ob: &OpenBotPalette, is_zh: bool) -> Div {
    let _ = FP_STATUS_AMBER_RGB;
    studio_card(ob).child(
        div()
            .py(px(14.0))
            .text_center()
            .text_size(px(11.5))
            .text_color(ob.text_muted())
            .child(if is_zh {
                "请先在「模板」页一键创建一个指纹环境，再配置代理、表面噪声或运行一致性自检。"
            } else {
                "Create a fingerprint profile in the Presets tab first to configure proxy, surface noise, or run an audit."
            }),
    )
}
