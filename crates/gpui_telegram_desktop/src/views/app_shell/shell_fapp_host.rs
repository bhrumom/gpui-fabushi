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

use crate::components::bots::fapp_host::{
    DesktopFappHost, DesktopFappInstallResult, is_fabushi_app_uri, parse_desktop_fapp_uri,
    set_active_desktop_fapp_host,
};
use crate::components::bots::fapp_host_sync::DesktopFappSyncCoordinator;
use crate::components::bots::fapp_host_ui::FappManageAction;
use crate::views::shell::AppShell;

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
    /// verified & installed offline, then projects all Desktop contributions.
    pub fn ensure_flagship_fapp_ready(&mut self, cx: &mut Context<Self>) -> Result<InstalledAppRecord, String> {
        let host = self.ensure_fapp_host();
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
        self.miniapps.fapp_installed_records = installed_records;
        self.miniapps.pending_fapp_permission_diff = host.pending_permission_diff();

        // Merge verified installed `.fapp` packages into installed & catalog entries with installed badges.
        for entry in installed_entries {
            if let Some(existing) = self
                .miniapps
                .installed_miniapps
                .iter_mut()
                .find(|e| e.app_id == entry.app_id)
            {
                *existing = entry.clone();
            } else {
                self.miniapps.installed_miniapps.push(entry.clone());
            }
            if let Some(existing) = self
                .miniapps
                .catalog_miniapps
                .iter_mut()
                .find(|e| e.app_id == entry.app_id)
            {
                existing.is_installed = entry.is_installed;
                existing.web_url = entry.web_url.clone();
            } else {
                self.miniapps.catalog_miniapps.push(entry);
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

    /// Launches a verified installed `.fapp` offline inside `BotAttachWebView` (`fabushi-app://`).
    pub fn launch_installed_fapp_offline(&mut self, app_id: &str, cx: &mut Context<Self>) -> bool {
        let host = self.ensure_fapp_host();
        let overlay = self.ensure_miniapp_overlay(cx);
        let launch_res = overlay.update(cx, |wv, wv_cx| {
            let res = wv.load_fapp_offline(Arc::clone(&host), app_id);
            wv_cx.notify();
            res
        });
        match launch_res {
            Ok(spec) => {
                self.miniapps.is_miniapp_minimized = false;
                self.miniapps.fapp_status_notice =
                    Some(format!("离线已启动 {} v{}", spec.name, spec.version));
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

    /// Executes a Desktop `.fapp` management action (Launch, A/B Rollback, Re-enable, Uninstall, Gate).
    pub fn handle_fapp_manage_action(&mut self, action: FappManageAction, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        match action {
            FappManageAction::LaunchOffline { app_id } => {
                let _ = self.launch_installed_fapp_offline(&app_id, cx);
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
                        let msg = if purge_data {
                            format!("已卸载 {app_id} 并清除本地数据")
                        } else {
                            format!("已卸载 {app_id}")
                        };
                        self.miniapps.fapp_status_notice = Some(msg.clone());
                        self.show_toast(msg, 3_500, cx);
                        self.sync_fapp_contributions(cx);
                    }
                    Ok(false) => {}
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

    /// Downloads and installs a `.fapp` package from the connected Fabushi server asynchronously,
    /// enforcing SHA-256 integrity and the Desktop Permission Diff Gate.
    pub fn download_and_install_remote_fapp(
        &mut self,
        app_id: String,
        version: String,
        pin_nav_rail: bool,
        cx: &mut Context<Self>,
    ) {
        let host = self.ensure_fapp_host();
        let client = Arc::clone(&self.client);
        let coordinator = DesktopFappSyncCoordinator::new(host);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = coordinator
                .download_and_install_via_client(&client, &app_id, &version, pin_nav_rail)
                .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(DesktopFappInstallResult::Installed(outcome)) => {
                        this.miniapps.pending_fapp_permission_diff = None;
                        this.show_toast(
                            format!("已下载并安装 {} v{}", outcome.record.name, outcome.record.version),
                            3_500,
                            cx,
                        );
                        this.sync_fapp_contributions(cx);
                    }
                    Ok(DesktopFappInstallResult::PendingPermissionDiff(gate)) => {
                        this.miniapps.pending_fapp_permission_diff = Some(gate);
                    }
                    Err(err) => {
                        this.show_toast(format!("下载安装失败: {err}"), 4_000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
