#![forbid(unsafe_code)]

//! `AppShell` orchestration for the Desktop `.fapp` Host subsystem (`DesktopFappHost`).
//!
//! Connects installed `.fapp` packages to Desktop surfaces without violating any layout redlines:
//! - Anchors `DesktopFappHost` at canonical `~/.fabushi/apps` via `FabushiLocalHarness` / `BrandConfigPaths`
//! - Installs/verifies the bundled flagship `com.fabushi.global-dharma` v1.4.0 offline
//! - Enforces the Permission Diff Gate confirmation flow on upgrades
//! - Exposes A/B Rollback, Circuit Breaker Re-enable, and Uninstall (+ optional data purge)
//! - Projects contributions into NavRail, Composer `/slash`, Context Inspector `Apps` L1 widgets,
//!   MiniApp Catalog installed entries, and the shared `FabushiToolCatalog`

use std::sync::Arc;

use fabushi_harness::apps::{HostShellAction, InstalledAppRecord};
use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;

use crate::components::bots::bot_attach_web_view::MiniAppPresentationMode;
use crate::components::bots::fapp_host::{
    DesktopFappHost, DesktopFappInstallResult, fapp_matches_miniapp, is_fabushi_app_uri,
    parse_desktop_fapp_uri, set_active_desktop_fapp_host,
};
use crate::components::bots::fapp_host_sync::DesktopFappSyncCoordinator;
use crate::components::bots::fapp_host_ui::FappManageAction;
use crate::views::app_shell::shell_actions::resolve_active_target_chat_id;
use crate::views::app_shell::shell_floating_tabs::{FloatingTabContent, SidePanelMiniAppTab};
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::side_panel::BROWSER_SIDE_PANEL_DEFAULT;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Returns (or lazily initializes) the single [`DesktopFappHost`] anchored at
    /// `~/.fabushi/apps` via `BrandConfigPaths` (or under an isolated test dir when running tests).
    pub fn ensure_fapp_host(&mut self) -> Arc<DesktopFappHost> {
        if let Some(ref existing) = self.miniapps.fapp_host {
            set_active_desktop_fapp_host(Some(Arc::clone(existing)));
            return Arc::clone(existing);
        }

        let harness = self.ensure_fabushi_harness();
        let apps_root = if !self.persist_account_stores
            || std::env::var("GPUI_OFFLINE_TEST").is_ok()
        {
            harness.storage_root().join("fapp_apps")
        } else {
            harness.canonical_brand_write_path("apps")
        };
        let device_id = format!(
            "fabushi-desktop-{}",
            harness.account_scope_slug().unwrap_or("default")
        );
        let host = DesktopFappHost::open_at(&apps_root, device_id)
            .or_else(|_| DesktopFappHost::open_default())
            .unwrap_or_else(|_| {
                let fallback = std::env::temp_dir().join("fabushi-desktop-apps-fallback");
                DesktopFappHost::open_at(fallback, "fabushi-desktop-fallback")
                    .expect("fallback DesktopFappHost init")
            });

        let host_arc = Arc::new(host);
        set_active_desktop_fapp_host(Some(Arc::clone(&host_arc)));
        self.miniapps.fapp_host = Some(Arc::clone(&host_arc));
        host_arc
    }

    /// Ensures the bundled official flagship `.fapp` (`com.fabushi.global-dharma` v1.4.0) is
    /// verified & installed offline, respecting explicit user uninstall tombstones, then projects
    /// all Desktop contributions.
    pub fn ensure_flagship_fapp_ready(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<InstalledAppRecord, String> {
        let host = self.ensure_fapp_host();
        if host.was_explicitly_uninstalled(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID) {
            self.sync_fapp_contributions(cx);
            return Err("flagship .fapp was explicitly uninstalled by user".to_string());
        }
        let rec = host.ensure_flagship_installed()?;
        self.sync_fapp_contributions(cx);
        Ok(rec)
    }

    /// Projects all installed `.fapp` contributions cleanly into:
    /// 1. NavRail (`fapp_nav_items`)
    /// 2. Composer `/slash` autocomplete (`fapp_slash_commands`)
    /// 3. Context Inspector `Apps` section (`fapp_inspector_sections`)
    /// 4. MiniApp Catalog installed entries (`installed_miniapps` / `catalog_miniapps`)
    /// 5. Shared `FabushiToolCatalog` (WebMCP / AI Tools)
    pub fn sync_fapp_contributions(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let _ = host.sync_contributions_to_tool_catalog();
        let snapshot = host.project_contributions();
        let installed_records = host.list_installed();
        let installed_entries = host.installed_as_miniapp_entries();

        self.miniapps.fapp_contributions = snapshot.clone();
        self.miniapps.fapp_installed_records = installed_records.clone();
        self.miniapps.pending_fapp_permission_diff = host.pending_permission_diff();

        // Remove stale offline-only `.fapp` entries that are no longer installed.
        let active_fapp_ids: std::collections::HashSet<&str> = installed_records
            .iter()
            .map(|r| r.app_id.as_str())
            .collect();
        self.miniapps.installed_miniapps.retain(|e| {
            !is_fabushi_app_uri(&e.web_url) || active_fapp_ids.contains(e.app_id.as_str())
        });
        for cat in &mut self.miniapps.catalog_miniapps {
            if is_fabushi_app_uri(&cat.web_url) && !active_fapp_ids.contains(cat.app_id.as_str()) {
                cat.is_installed = false;
            }
        }

        // Merge verified installed `.fapp` packages into installed & catalog entries WITHOUT
        // clobbering existing online web URLs so dual-mode apps retain both modes.
        for entry in installed_entries {
            if let Some(existing) = self
                .miniapps
                .installed_miniapps
                .iter_mut()
                .find(|e| e.app_id == entry.app_id)
            {
                let prev_online = (!existing.web_url.trim().is_empty()
                    && !is_fabushi_app_uri(&existing.web_url))
                .then(|| existing.web_url.clone());
                *existing = entry.clone();
                if let Some(online_url) = prev_online {
                    existing.web_url = online_url;
                }
            } else {
                self.miniapps.installed_miniapps.push(entry.clone());
            }
            if let Some(existing) = self.miniapps.catalog_miniapps.iter_mut().find(|e| {
                e.app_id == entry.app_id
                    || fapp_matches_miniapp(
                        &entry.app_id,
                        Some(&entry.bot_username),
                        Some(&entry.short_name),
                        &e.bot_username,
                        &e.short_name,
                    )
            }) {
                existing.is_installed = entry.is_installed;
                if existing.web_url.trim().is_empty() {
                    existing.web_url = entry.web_url.clone();
                }
            } else {
                self.miniapps.catalog_miniapps.push(entry);
            }
        }

        // Keep live MiniApp WebViews' paired offline install status up to date.
        for ov in self.all_miniapp_entities() {
            let paired_id = ov.read(cx).paired_fapp_app_id.clone();
            if let Some(aid) = paired_id {
                let now_inst = active_fapp_ids.contains(aid.as_str());
                if ov.read(cx).paired_fapp_installed != now_inst {
                    ov.update(cx, |w, wcx| {
                        w.paired_fapp_installed = now_inst;
                        wcx.notify();
                    });
                }
            }
        }

        let nav_items = snapshot.nav_rail.clone();
        self.nav_rail.update(cx, |nr, nr_cx| {
            nr.set_fapp_nav_items(nav_items.clone());
            nr_cx.notify();
        });
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_fapp_nav_items(nav_items);
            scx.notify();
        });

        let hub_records = self.miniapps.fapp_installed_records.clone();
        self.content_hub.update(cx, |hub, hcx| {
            hub.installed_fapp_records = hub_records;
            hcx.notify();
        });
        self.sync_local_miniapps_to_content_hub(cx);

        let slash_items: Vec<_> = snapshot
            .slash_commands
            .iter()
            .map(|c| c.to_composer_item())
            .collect();
        self.composer.update(cx, |comp, comp_cx| {
            comp.set_fapp_slash_commands(slash_items);
            comp_cx.notify();
        });

        let inspector_sections = snapshot.context_inspector.clone();
        self.inspector.update(cx, |insp, insp_cx| {
            insp.set_fapp_inspector_sections(inspector_sections);
            insp_cx.notify();
        });
    }

    /// Installs or upgrades `.fapp` bytes through the Permission Diff Gate.
    pub fn install_fapp_bytes_with_gate(
        &mut self,
        fapp_bytes: &[u8],
        pin_nav_rail: bool,
        cx: &mut Context<Self>,
    ) -> Result<DesktopFappInstallResult, String> {
        let host = self.ensure_fapp_host();
        let res = host
            .install_package_with_gate(fapp_bytes, pin_nav_rail)
            .map_err(|e| e.to_string())?;
        match &res {
            DesktopFappInstallResult::Installed(outcome) => {
                self.miniapps.pending_fapp_permission_diff = None;
                let msg = format!(
                    "已安装 {} v{}",
                    outcome.record.name, outcome.record.version
                );
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 3_500, cx);
                self.sync_fapp_contributions(cx);
            }
            DesktopFappInstallResult::PendingPermissionDiff(gate) => {
                self.miniapps.pending_fapp_permission_diff = Some(gate.clone());
                self.miniapps.fapp_status_notice = Some(format!(
                    "{} 请求新增权限，请确认后升级",
                    gate.app_name
                ));
            }
        }
        cx.notify();
        Ok(res)
    }

    /// Approves the staged Permission Diff Gate upgrade and activates the new A/B slot.
    pub fn approve_fapp_permission_diff(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        match host.approve_pending_permission_diff() {
            Ok(outcome) => {
                self.miniapps.pending_fapp_permission_diff = None;
                let msg = format!(
                    "已授权并升级 {} v{}",
                    outcome.record.name, outcome.record.version
                );
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 3_500, cx);
                self.sync_fapp_contributions(cx);
            }
            Err(err) => {
                let msg = format!("升级失败: {err}");
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 4_000, cx);
            }
        }
        cx.notify();
    }

    /// Rejects and dismisses the staged Permission Diff Gate prompt.
    pub fn reject_fapp_permission_diff(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let _ = host.reject_pending_permission_diff();
        self.miniapps.pending_fapp_permission_diff = None;
        self.miniapps.fapp_status_notice = Some("已取消应用升级".to_string());
        cx.notify();
    }

    /// Launches a verified installed `.fapp` offline inside a right-sidebar `SidePanelMiniAppTab`
    /// (`fabushi-app://`), reusing an already-open floating or docked tab for the same `app_id`.
    pub fn launch_installed_fapp_offline(&mut self, app_id: &str, cx: &mut Context<Self>) -> bool {
        let host = self.ensure_fapp_host();
        self.miniapps.pending_launch_mode_choice = None;

        // Ensure Chats workspace is active so right-sidebar / floating tabs are immediately visible.
        if self.active_panel != ActiveWorkspacePanel::Chats {
            self.clear_ime_and_blur_content_hub_for_transition(true, cx);
            self.leave_browser_panel_if_active(cx);
            self.leave_community_panel_if_active(cx);
            self.active_panel = ActiveWorkspacePanel::Chats;
            self.nav_rail.update(cx, |nr, ncx| {
                nr.select(NavDestination::Chats);
                ncx.notify();
            });
            self.sync_apple_sidebar_to_active_panel(cx);
        }
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.blur_side_terminals(cx);
        self.cancel_floating_profile_card_immediately(cx);

        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );

        // 1. Reuse floating window in active chat if already open in offline mode for this `app_id`.
        if let Some(cid) = active_chat {
            if let Some((win_id, ov)) = self
                .floating_tabs
                .windows_for_chat(cid)
                .into_iter()
                .rev()
                .find_map(|fw| match &fw.content {
                    FloatingTabContent::MiniApp(tab)
                        if tab.webview.read(cx).fapp_offline_mode
                            && (tab.app_id.as_deref() == Some(app_id)
                                || tab.webview.read(cx).active_fapp_id.as_deref()
                                    == Some(app_id)) =>
                    {
                        Some((fw.id.clone(), tab.webview.clone()))
                    }
                    _ => None,
                })
            {
                if let Some(fw) = self
                    .floating_tabs
                    .windows
                    .iter_mut()
                    .find(|w| w.id == win_id)
                {
                    fw.collapsed = false;
                }
                self.floating_tabs.bring_to_front(&win_id);
                self.miniapps.miniapp_overlay = Some(ov);
                self.miniapps.is_miniapp_minimized = false;
                self.bring_floating_window_native_front(&win_id, cx);
                cx.notify();
                return true;
            }
        }

        // 2. Reuse existing docked right-sidebar tab if already running offline for this `app_id`.
        if let Some((inst_id, ov)) = self
            .bot_fusion
            .side_panel
            .miniapp_tabs
            .iter()
            .find(|t| {
                t.webview.read(cx).fapp_offline_mode
                    && (t.app_id.as_deref() == Some(app_id)
                        || t.webview.read(cx).active_fapp_id.as_deref() == Some(app_id))
            })
            .map(|t| (t.instance_id.clone(), t.webview.clone()))
        {
            self.miniapps.miniapp_overlay = Some(ov);
            self.miniapps.is_miniapp_minimized = false;
            self.select_side_panel_miniapp_tab(inst_id, cx);
            cx.notify();
            return true;
        }

        // 3. Spawn a first-class right-sidebar MiniApp tab (`MiniAppPresentationMode::SidePanel`).
        let fresh = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
        let launch_res = fresh.update(cx, |wv, wv_cx| {
            let res = wv.load_fapp_offline(Arc::clone(&host), app_id);
            wv_cx.notify();
            res
        });
        match launch_res {
            Ok(spec) => {
                let instance_id = self.bot_fusion.side_panel.alloc_miniapp_instance_id();
                let tab = SidePanelMiniAppTab {
                    instance_id: instance_id.clone(),
                    bot_username: spec.compat_bot_username.clone(),
                    short_name: spec.compat_short_name.clone(),
                    app_title: spec.name.clone(),
                    url: spec.entry_uri.clone(),
                    app_id: Some(spec.app_id.clone()),
                    source_chat_id: active_chat,
                    webview: fresh.clone(),
                };
                if !self.bot_fusion.side_panel.user_resized_width
                    && self.bot_fusion.side_panel.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
                {
                    self.bot_fusion.side_panel.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
                }
                self.bot_fusion.side_panel.open_miniapp_tab(tab);
                self.miniapps.miniapp_overlay = Some(fresh);
                self.miniapps.is_miniapp_minimized = false;
                self.miniapps.fapp_status_notice =
                    Some(format!("离线已启动 {} v{}", spec.name, spec.version));
                self.sync_unified_side_panel_flags(cx);
                self.reconcile_chat_scoped_toasts(cx);
                cx.notify();
                true
            }
            Err(err) => {
                let msg = format!("无法启动应用 {app_id}: {err}");
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 4_000, cx);
                cx.notify();
                false
            }
        }
    }

    /// Handles a `fabushi-app://<app_id>/<rel_path>` URI by launching the verified local `.fapp`.
    pub fn try_launch_fapp_uri(&mut self, raw_uri: &str, cx: &mut Context<Self>) -> bool {
        if !is_fabushi_app_uri(raw_uri) {
            return false;
        }
        let Ok((app_id, _)) = parse_desktop_fapp_uri(raw_uri) else {
            return false;
        };
        self.launch_installed_fapp_offline(&app_id, cx)
    }

    /// Intercepts Composer `/slash` input matching an active installed `.fapp` (e.g. `/dharma`, `/zen`).
    pub fn try_handle_fapp_slash_command(&mut self, raw_input: &str, cx: &mut Context<Self>) -> bool {
        if !raw_input.trim().starts_with('/') {
            return false;
        }
        let host = self.ensure_fapp_host();
        let Some(result) = host.dispatch_slash_command(raw_input) else {
            return false;
        };
        self.miniapps.fapp_status_notice = Some(result.status_message.clone());
        self.show_toast(result.status_message.clone(), 3_000, cx);
        if result.launch_app {
            let _ = self.launch_installed_fapp_offline(&result.app_id, cx);
        }
        cx.notify();
        true
    }

    /// Closes any currently open right-sidebar tab, floating window, or legacy modal running `app_id` offline.
    fn close_running_offline_fapp_instances(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let side_ids: Vec<String> = self
            .bot_fusion
            .side_panel
            .miniapp_tabs
            .iter()
            .filter(|t| {
                t.webview.read(cx).fapp_offline_mode
                    && (t.app_id.as_deref() == Some(app_id)
                        || t.webview.read(cx).active_fapp_id.as_deref() == Some(app_id))
            })
            .map(|t| t.instance_id.clone())
            .collect();
        for inst_id in side_ids {
            self.close_side_panel_miniapp_tab(inst_id, cx);
        }
        let float_ids: Vec<String> = self
            .floating_tabs
            .windows
            .iter()
            .filter(|fw| match &fw.content {
                FloatingTabContent::MiniApp(t) => {
                    t.webview.read(cx).fapp_offline_mode
                        && (t.app_id.as_deref() == Some(app_id)
                            || t.webview.read(cx).active_fapp_id.as_deref() == Some(app_id))
                }
                _ => false,
            })
            .map(|fw| fw.id.clone())
            .collect();
        for win_id in float_ids {
            self.close_floating_window(&win_id, cx);
        }
        if let Some(ov) = self.miniapps.miniapp_overlay.clone() {
            let matches_legacy = {
                let r = ov.read(cx);
                r.fapp_offline_mode && r.active_fapp_id.as_deref() == Some(app_id)
            };
            if matches_legacy {
                self.close_miniapp_entity(&ov, cx);
            }
        }
    }

    /// Executes a Desktop `.fapp` management action (Launch Offline/Online, A/B Rollback, Re-enable, Uninstall, Gate).
    pub fn handle_fapp_manage_action(&mut self, action: FappManageAction, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        match action {
            FappManageAction::LaunchOffline { app_id } => {
                let _ = self.launch_installed_fapp_offline(&app_id, cx);
            }
            FappManageAction::LaunchOnline {
                bot_username,
                short_name,
                web_url,
            } => {
                self.launch_miniapp_online_explicit(
                    &bot_username,
                    &short_name,
                    None,
                    MiniAppLaunchMode::DirectLink,
                    None,
                    web_url,
                    cx,
                );
            }
            FappManageAction::Rollback { app_id } => match host.rollback_app(&app_id) {
                Ok(rec) => {
                    let msg = format!("已回滚 {} 至 v{}", rec.name, rec.version);
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 3_500, cx);
                    self.sync_fapp_contributions(cx);
                }
                Err(err) => {
                    let msg = format!("回滚失败: {err}");
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 4_000, cx);
                }
            },
            FappManageAction::Reenable { app_id } => match host.reenable_app(&app_id) {
                Ok(rec) => {
                    let msg = format!("已重新启用 {}", rec.name);
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 3_500, cx);
                    self.sync_fapp_contributions(cx);
                }
                Err(err) => {
                    let msg = format!("重新启用失败: {err}");
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 4_000, cx);
                }
            },
            FappManageAction::Uninstall { app_id, purge_data } => {
                self.close_running_offline_fapp_instances(&app_id, cx);
                match host.uninstall_app(&app_id, purge_data) {
                    Ok(true) => {
                        self.miniapps
                            .installed_miniapps
                            .retain(|e| e.app_id != app_id);
                        for cat in &mut self.miniapps.catalog_miniapps {
                            if cat.app_id == app_id {
                                cat.is_installed = false;
                            }
                        }
                        if self
                            .miniapps
                            .pending_launch_mode_choice
                            .as_ref()
                            .is_some_and(|c| c.fapp_app_id == app_id)
                        {
                            self.miniapps.pending_launch_mode_choice = None;
                        }
                        let msg = if purge_data {
                            format!("已卸载 {app_id} 并清除本地数据")
                        } else {
                            format!("已卸载 {app_id}")
                        };
                        self.miniapps.fapp_status_notice = Some(msg.clone());
                        self.show_toast(msg, 3_500, cx);
                        self.sync_fapp_contributions(cx);
                    }
                    Ok(false) => {
                        self.sync_fapp_contributions(cx);
                    }
                    Err(err) => {
                        let msg = format!("卸载失败: {err}");
                        self.miniapps.fapp_status_notice = Some(msg.clone());
                        self.show_toast(msg, 4_000, cx);
                    }
                }
            }
            FappManageAction::ApprovePermissionDiff => self.approve_fapp_permission_diff(cx),
            FappManageAction::RejectPermissionDiff => self.reject_fapp_permission_diff(cx),
            FappManageAction::TriggerInspectorAction { app_id, action_id } => {
                let msg = format!("执行应用操作: {app_id}::{action_id}");
                self.miniapps.fapp_status_notice = Some(msg);
                let _ = self.launch_installed_fapp_offline(&app_id, cx);
            }
        }
        cx.notify();
    }

    /// Handles outbound `fabushi.host.v1` shell actions forwarded from `BotAttachWebView`.
    pub fn handle_fapp_shell_action(&mut self, action: HostShellAction, cx: &mut Context<Self>) {
        match action.method.as_str() {
            "chat.sendCard" | "chat.sendData" => {
                let msg = format!("应用 {} 已提交消息卡片数据", action.app_id);
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 3_000, cx);
            }
            "workflow.trigger" => {
                let wf = action
                    .payload
                    .get("workflowId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("workflow");
                let msg = format!("已触发工作流 {}::{}", action.app_id, wf);
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 3_000, cx);
            }
            "host.appQuarantined" => {
                let msg = action
                    .payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("应用 {} 已触发熔断隔离", action.app_id));
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 4_500, cx);
                self.sync_fapp_contributions(cx);
            }
            _ => {}
        }
    }

    /// Downloads and installs a `.fapp` package from the connected Fabushi server asynchronously
    /// (with instant bundled fallback for the official flagship package), enforcing SHA-256
    /// integrity and the Desktop Permission Diff Gate.
    pub fn download_and_install_remote_fapp(
        &mut self,
        app_id: String,
        version: String,
        pin_nav_rail: bool,
        cx: &mut Context<Self>,
    ) {
        self.download_and_install_remote_fapp_with_launch(
            app_id,
            version,
            pin_nav_rail,
            false,
            cx,
        );
    }

    /// Downloads and installs a `.fapp` package and optionally launches it offline immediately.
    pub fn download_and_install_remote_fapp_with_launch(
        &mut self,
        app_id: String,
        version: String,
        pin_nav_rail: bool,
        launch_after_install: bool,
        cx: &mut Context<Self>,
    ) {
        let host = self.ensure_fapp_host();
        // Official bundled flagship `.fapp` installs immediately & offline without requiring network.
        if app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
            && (version.trim().is_empty()
                || version == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION)
        {
            match host.install_flagship_package() {
                Ok(DesktopFappInstallResult::Installed(outcome)) => {
                    self.miniapps.pending_fapp_permission_diff = None;
                    let installed_id = outcome.record.app_id.clone();
                    let msg = format!(
                        "已安装离线应用 {} v{}",
                        outcome.record.name, outcome.record.version
                    );
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 3_500, cx);
                    self.sync_fapp_contributions(cx);
                    if launch_after_install {
                        let _ = self.launch_installed_fapp_offline(&installed_id, cx);
                    }
                    cx.notify();
                    return;
                }
                Ok(DesktopFappInstallResult::PendingPermissionDiff(gate)) => {
                    self.miniapps.pending_fapp_permission_diff = Some(gate);
                    cx.notify();
                    return;
                }
                Err(err) => {
                    self.show_toast(format!("安装失败: {err}"), 4_000, cx);
                    cx.notify();
                    return;
                }
            }
        }

        let client = Arc::clone(&self.client);
        let host_for_fallback = Arc::clone(&host);
        let coordinator = DesktopFappSyncCoordinator::new(host);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = coordinator
                .download_and_install_via_client(&client, &app_id, &version, pin_nav_rail)
                .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(DesktopFappInstallResult::Installed(outcome)) => {
                        this.miniapps.pending_fapp_permission_diff = None;
                        let installed_id = outcome.record.app_id.clone();
                        this.show_toast(
                            format!(
                                "已下载并安装 {} v{}",
                                outcome.record.name, outcome.record.version
                            ),
                            3_500,
                            cx,
                        );
                        this.sync_fapp_contributions(cx);
                        if launch_after_install {
                            let _ = this.launch_installed_fapp_offline(&installed_id, cx);
                        }
                    }
                    Ok(DesktopFappInstallResult::PendingPermissionDiff(gate)) => {
                        this.miniapps.pending_fapp_permission_diff = Some(gate);
                    }
                    Err(err) => {
                        if app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID {
                            if let Ok(DesktopFappInstallResult::Installed(outcome)) =
                                host_for_fallback.install_flagship_package()
                            {
                                let installed_id = outcome.record.app_id.clone();
                                this.show_toast(
                                    format!(
                                        "已安装内置离线应用 {} v{}",
                                        outcome.record.name, outcome.record.version
                                    ),
                                    3_500,
                                    cx,
                                );
                                this.sync_fapp_contributions(cx);
                                if launch_after_install {
                                    let _ = this.launch_installed_fapp_offline(&installed_id, cx);
                                }
                                cx.notify();
                                return;
                            }
                        }
                        this.show_toast(format!("下载安装失败: {err}"), 4_000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
