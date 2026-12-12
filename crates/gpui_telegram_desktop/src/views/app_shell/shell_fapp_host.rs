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
use std::time::Duration;

use fabushi_harness::apps::{
    AppAuthorSpec, AppDistributionKind as HarnessDistributionKind,
    AppPlatform as HarnessPlatform, AppStoreListingSpec as HarnessListingSpec,
    AppTrustTier as HarnessTrustTier, FABUSHI_APP_SCHEMA_V1, FabushiAppManifestV1,
    HostBridgeResponse, HostShellAction, HostedWebAppSpec as HarnessHostedWebAppSpec,
    InstalledAppRecord, InstalledAppStatus, RPC_ERR_INVALID_PARAMS, RPC_ERR_PAYMENT_CANCELLED,
    RPC_ERR_PAYMENT_FAILED, RPC_ERR_PERMISSION_DENIED, RPC_ERR_SCOPE_DENIED,
};
use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_proto::message::MessageContent;
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    CancelMiniAppOrderRequest, MiniAppOrderDetailResponse, MiniAppOrderStatus, MiniAppPaymentRail,
    MiniAppPlatform, PayMiniAppOrderRequest,
};
use gpui_telegram_proto::miniapp_contracts::{MiniAppActionRequest, MiniAppLaunchMode};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppDistributionKind as ProtoDistributionKind,
};
use gpui_telegram_proto::miniapp_submission_contracts::ReportAppRequest;

use crate::components::bots::bot_attach_web_view::MiniAppPresentationMode;
use crate::components::bots::fapp_host::{
    DesktopFappHost, DesktopFappInstallResult, DesktopHostedLaunchPlan, NativePaymentOrigin,
    PendingAuthScopeConsentModal, PendingNativePaymentSheet, fapp_matches_miniapp,
    is_fabushi_app_uri, parse_desktop_fapp_uri, pay_response_to_bridge_json,
    sanitized_fapp_compat_bot_and_short, set_active_desktop_fapp_host,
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
        let server_url = (!self.client.config.server_url.trim().is_empty())
            .then(|| self.client.config.server_url.clone());
        if let Some(ref existing) = self.miniapps.fapp_host {
            let existing = Arc::clone(existing);
            existing.set_host_server_url(server_url);
            if self.is_authenticated && self.client.token().is_some() {
                existing.attach_auth_payment_client(Some(Arc::clone(&self.client)));
            } else {
                existing.attach_auth_payment_client(None);
            }
            let harness = self.ensure_fabushi_harness();
            if !harness.has_wasm_backend() {
                harness.attach_plugin_dispatcher(Arc::clone(existing.dispatcher()));
            }
            set_active_desktop_fapp_host(Some(Arc::clone(&existing)));
            self.miniapps.local_bridge_state.write().fapp_host = Some(Arc::clone(&existing));
            return existing;
        }

        let harness = self.ensure_fabushi_harness();
        let apps_root = harness.workflow_service().apps_root();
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
        host_arc.set_host_server_url(server_url);
        if self.is_authenticated && self.client.token().is_some() {
            host_arc.attach_auth_payment_client(Some(Arc::clone(&self.client)));
        }
        harness.attach_plugin_dispatcher(Arc::clone(host_arc.dispatcher()));
        set_active_desktop_fapp_host(Some(Arc::clone(&host_arc)));
        self.miniapps.fapp_host = Some(Arc::clone(&host_arc));
        self.miniapps.local_bridge_state.write().fapp_host = Some(Arc::clone(&host_arc));
        host_arc
    }

    /// Synchronizes the Desktop `HostAuthPaymentDelegate` and connected server base URL on the
    /// active [`DesktopFappHost`] whenever the user logs in, switches accounts, refreshes tokens,
    /// or logs out.
    pub fn sync_fapp_host_auth_delegate(&mut self) {
        let server_url = (!self.client.config.server_url.trim().is_empty())
            .then(|| self.client.config.server_url.clone());
        if let Some(ref host) = self.miniapps.fapp_host {
            host.set_host_server_url(server_url);
            if self.is_authenticated && self.client.token().is_some() {
                host.attach_auth_payment_client(Some(Arc::clone(&self.client)));
            } else {
                host.attach_auth_payment_client(None);
            }
        }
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

        // Remove stale offline-only `.fapp` and locally-projected `hostedUrl` entries that are no longer active.
        let hosted_records = host.list_hosted_installed_records();
        let active_fapp_ids: std::collections::HashSet<&str> = installed_records
            .iter()
            .map(|r| r.app_id.as_str())
            .collect();
        let active_hosted_ids: std::collections::HashSet<&str> = hosted_records
            .iter()
            .map(|r| r.app_id.as_str())
            .collect();
        self.miniapps.installed_miniapps.retain(|e| {
            if is_fabushi_app_uri(&e.web_url) {
                return active_fapp_ids.contains(e.app_id.as_str());
            }
            if crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                &e.bot_username,
            )
            .is_none()
            {
                return active_hosted_ids.contains(e.app_id.as_str());
            }
            true
        });
        self.miniapps.catalog_miniapps.retain(|e| {
            if is_fabushi_app_uri(&e.web_url) {
                return true;
            }
            if crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                &e.bot_username,
            )
            .is_none()
            {
                return active_hosted_ids.contains(e.app_id.as_str());
            }
            true
        });
        for cat in &mut self.miniapps.catalog_miniapps {
            if is_fabushi_app_uri(&cat.web_url) && !active_fapp_ids.contains(cat.app_id.as_str()) {
                cat.is_installed = false;
            }
        }

        // Merge verified installed `.fapp` packages into installed & catalog entries WITHOUT
        // clobbering existing online web URLs so dual-mode apps retain both modes.
        let is_flagship_entry = |e: &gpui_telegram_proto::miniapp_contracts::MiniAppEntry| -> bool {
            e.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
                || e.bot_user_id == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID
                || crate::components::bots::fapp_host::is_reserved_first_party_bot_username(
                    &e.bot_username,
                )
        };
        for entry in installed_entries {
            let entry_is_official_flagship =
                entry.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
                    && entry.bot_user_id
                        == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
            let catalog_real_bot_user_id = self
                .miniapps
                .catalog_miniapps
                .iter()
                .find(|e| {
                    if is_flagship_entry(e) && !entry_is_official_flagship {
                        return false;
                    }
                    e.bot_user_id > 0
                        && e.bot_user_id
                            != gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID
                        && (e.app_id == entry.app_id
                            || fapp_matches_miniapp(
                                &entry.app_id,
                                Some(&entry.bot_username),
                                Some(&entry.short_name),
                                &e.bot_username,
                                &e.short_name,
                            ))
                })
                .map(|e| e.bot_user_id);
            if let Some(existing) = self.miniapps.installed_miniapps.iter_mut().find(|e| {
                if is_flagship_entry(e) && !entry_is_official_flagship {
                    return false;
                }
                e.app_id == entry.app_id
                    || fapp_matches_miniapp(
                        &entry.app_id,
                        Some(&entry.bot_username),
                        Some(&entry.short_name),
                        &e.bot_username,
                        &e.short_name,
                    )
            }) {
                let prev_online = (!existing.web_url.trim().is_empty()
                    && !is_fabushi_app_uri(&existing.web_url))
                .then(|| existing.web_url.clone());
                let prev_bot_user_id = catalog_real_bot_user_id
                    .or_else(|| (existing.bot_user_id > 0).then_some(existing.bot_user_id));
                let prev_manifest_url = existing.manifest_url.clone();
                let prev_cap_manifest = existing.capability_manifest.clone();
                let prev_tools = existing.discovered_tools.clone();
                let prev_resources = existing.discovered_resources.clone();
                let prev_caps_ts = existing.capabilities_updated_at;
                *existing = entry.clone();
                if let Some(online_url) = prev_online {
                    existing.web_url = online_url;
                }
                if let Some(bid) = prev_bot_user_id {
                    existing.bot_user_id = bid;
                }
                if existing.manifest_url.is_none() {
                    existing.manifest_url = prev_manifest_url;
                }
                if existing.capability_manifest.is_none() {
                    existing.capability_manifest = prev_cap_manifest;
                }
                if existing.discovered_tools.is_empty() && !prev_tools.is_empty() {
                    existing.discovered_tools = prev_tools;
                }
                if existing.discovered_resources.is_empty() && !prev_resources.is_empty() {
                    existing.discovered_resources = prev_resources;
                }
                if prev_caps_ts > existing.capabilities_updated_at {
                    existing.capabilities_updated_at = prev_caps_ts;
                }
            } else {
                let mut inserted = entry.clone();
                if let Some(bid) = catalog_real_bot_user_id {
                    inserted.bot_user_id = bid;
                }
                self.miniapps.installed_miniapps.push(inserted);
            }
            if let Some(existing) = self.miniapps.catalog_miniapps.iter_mut().find(|e| {
                if is_flagship_entry(e) && !entry_is_official_flagship {
                    return false;
                }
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
                if existing.capability_manifest.is_none() && entry.capability_manifest.is_some() {
                    existing.capability_manifest = entry.capability_manifest.clone();
                }
                if entry.capabilities_updated_at > existing.capabilities_updated_at {
                    existing.capabilities_updated_at = entry.capabilities_updated_at;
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
            hub.installed_hosted_records = hosted_records;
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

        self.sync_installed_plugin_automations_with_scheduler(&host, cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.sync_settings_plugins_snapshot(cx);
        if self.community_workspace.is_some() {
            self.sync_moments_vertical_snapshots(cx);
        } else if self.scenes_workspace.is_some() {
            self.push_moments_items_to_scenes_workspace(cx);
        }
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

    fn prepare_side_panel_for_standalone_miniapp(&mut self, cx: &mut Context<Self>) {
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
        if !self.bot_fusion.side_panel.user_resized_width
            && self.bot_fusion.side_panel.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
        {
            self.bot_fusion.side_panel.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
        }
    }

    /// Launches a verified installed `.fapp` Plugin (or installed `hostedUrl` app) cleanly into a
    /// right-sidebar `SidePanelMiniAppTab` (draggable into any chat as a `ChatFloatingWindow`),
    /// reusing an already-open offline Plugin tab for the same `app_id` without ever overwriting
    /// an open online Web App Mini App tab.
    pub fn launch_installed_fapp_offline(&mut self, app_id: &str, cx: &mut Context<Self>) -> bool {
        self.launch_installed_fapp_offline_with_reload(app_id, false, cx)
    }

    /// Always opens a verified installed `.fapp` Plugin in a brand-new right-sidebar tab,
    /// leaving all existing Mini App and Plugin tabs untouched.
    pub fn launch_installed_fapp_offline_new_tab(
        &mut self,
        app_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.launch_installed_fapp_offline_with_policy(
            app_id,
            None,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::NewTab,
            false,
            cx,
        )
        .is_some()
    }

    /// Launches or restores an installed `.fapp` Plugin (or `hostedUrl` app), optionally
    /// force-reloading an already-open offline `BotAttachWebView` so iterative Bot/Studio localDev
    /// edits appear immediately.
    pub fn launch_installed_fapp_offline_with_reload(
        &mut self,
        app_id: &str,
        force_reload: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.launch_installed_fapp_offline_for_chat(app_id, None, force_reload, cx)
    }

    /// Launches or restores an installed `.fapp` Plugin scoped to `target_chat_id` (or the
    /// currently active chat when `None`) using the safe non-overwriting default policy
    /// (`ReuseSameKindOrNew`).
    pub(crate) fn launch_installed_fapp_offline_for_chat(
        &mut self,
        app_id: &str,
        target_chat_id: Option<u64>,
        force_reload: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.launch_installed_fapp_offline_with_policy(
            app_id,
            target_chat_id,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            force_reload,
            cx,
        )
        .is_some()
    }

    /// Resolves a numeric Telegram `bot_user_id` from a numeric ID string, `@username`,
    /// `FabushiBotSummaryDto.agent_id`, or mapped OpenBot agent ID across live Desktop registries.
    fn resolve_bot_user_id_by_ref(&self, raw_ref: &str) -> Option<u64> {
        let trimmed = raw_ref.trim();
        if trimmed.is_empty() {
            return None;
        }
        let clean = trimmed.trim_start_matches('@');
        if let Ok(uid) = clean.parse::<u64>() {
            if uid > 0 {
                return Some(uid);
            }
        }
        if let Some(fb) = self.miniapps.fabushi_bots.iter().find(|fb| {
            fb.bot_user_id > 0
                && (fb
                    .username
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(clean)
                    || fb.agent_id.trim().eq_ignore_ascii_case(trimmed)
                    || self
                        .bot_fusion
                        .agent_map
                        .get(fb.agent_id.trim())
                        .is_some_and(|mapped| mapped.eq_ignore_ascii_case(trimmed)))
        }) {
            return Some(fb.bot_user_id as u64);
        }
        if let Some(entry) = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|e| {
                e.bot_user_id > 0
                    && e.bot_username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(clean)
            })
        {
            return Some(entry.bot_user_id as u64);
        }
        if let Some(bot) = self
            .miniapps
            .my_bots
            .iter()
            .chain(self.miniapps.attach_menu_bots.iter())
            .find(|b| {
                b.bot_user_id > 0
                    && b.username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(clean)
            })
        {
            return Some(bot.bot_user_id as u64);
        }
        None
    }

    /// Resolves `(companion_bot_user_id, companion_bot_username)` for a workflow's `owner_bot_id`
    /// so packaged automation plugins automatically carry their mounted Companion Bot identity.
    fn resolve_companion_bot_identity_for_owner(
        &self,
        owner_bot_id: Option<&str>,
    ) -> (Option<i64>, Option<String>) {
        let Some(raw) = owner_bot_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return (None, None);
        };
        let clean = raw.trim_start_matches('@');
        let parsed_uid = clean.parse::<i64>().ok().filter(|&id| id > 0);

        if let Some(fb) = self.miniapps.fabushi_bots.iter().find(|fb| {
            parsed_uid.is_some_and(|uid| fb.bot_user_id == uid)
                || fb
                    .username
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(clean)
                || fb.agent_id.trim().eq_ignore_ascii_case(raw)
                || self
                    .bot_fusion
                    .agent_map
                    .get(fb.agent_id.trim())
                    .is_some_and(|mapped| mapped.eq_ignore_ascii_case(raw))
        }) {
            let uid = (fb.bot_user_id > 0).then_some(fb.bot_user_id);
            let un = fb.username.trim().trim_start_matches('@');
            return (uid, (!un.is_empty()).then(|| un.to_string()));
        }

        if let Some(bot) = self
            .miniapps
            .my_bots
            .iter()
            .chain(self.miniapps.attach_menu_bots.iter())
            .find(|b| {
                parsed_uid.is_some_and(|uid| b.bot_user_id == uid)
                    || b.username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(clean)
            })
        {
            let uid = (bot.bot_user_id > 0).then_some(bot.bot_user_id);
            let un = bot.username.trim().trim_start_matches('@');
            return (uid, (!un.is_empty()).then(|| un.to_string()));
        }

        if let Some(entry) = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|e| {
                parsed_uid.is_some_and(|uid| e.bot_user_id == uid)
                    || e.bot_username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(clean)
            })
        {
            let uid = (entry.bot_user_id > 0).then_some(entry.bot_user_id);
            let un = entry.bot_username.trim().trim_start_matches('@');
            return (uid, (!un.is_empty()).then(|| un.to_string()));
        }

        if parsed_uid.is_some() {
            return (parsed_uid, None);
        }
        if raw.starts_with('@') && !clean.is_empty() {
            return (None, Some(clean.to_string()));
        }
        (None, None)
    }

    /// Universally resolves the mounted Companion Bot `bot_user_id` for any installed plugin:
    /// 1. Official flagship `.fapp` (`FLAGSHIP_APP_ID`) -> `resolve_flagship_companion_bot_id()`.
    /// 2. `installed_rec.manifest.author.creator_bot_user_id` (`> 0`).
    /// 3. `installed_rec.manifest.compat.bot_username` matched across local bot/miniapp registries.
    /// 4. Bound workflows in `FabushiWorkflowService::list_workflows_by_plugin(app_id)` via `owner_bot_id`.
    pub(crate) fn resolve_plugin_companion_bot_id(
        &self,
        app_id: &str,
        installed_rec: Option<&InstalledAppRecord>,
    ) -> Option<u64> {
        if app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID {
            return self.resolve_flagship_companion_bot_id();
        }
        if let Some(rec) = installed_rec {
            if let Some(bid) = rec.manifest.author.creator_bot_user_id.filter(|&id| id > 0) {
                return Some(bid as u64);
            }
            if let Some(un) = rec
                .manifest
                .compat
                .as_ref()
                .and_then(|c| c.bot_username.as_deref())
                .map(|s| s.trim().trim_start_matches('@'))
                .filter(|s| !s.is_empty())
            {
                if let Some(bid) = self.resolve_bot_user_id_by_ref(un) {
                    return Some(bid);
                }
            }
        }
        if let Some(svc) = self.fabushi_harness.as_ref().map(|h| h.workflow_service()) {
            if let Ok(bound) = svc.list_workflows_by_plugin(app_id) {
                for wf in bound {
                    if let Some(owner) = wf
                        .owner_bot_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(bid) = self.resolve_bot_user_id_by_ref(owner) {
                            return Some(bid);
                        }
                    }
                }
            }
        }
        None
    }

    /// Policy-aware offline `.fapp` Plugin launcher returning the opened/focused/replaced `tab_id`.
    ///
    /// Invariants:
    /// - `ReuseSameKindOrNew`: ONLY reuses an existing OFFLINE `.fapp` Plugin tab (`fapp_offline_mode == true`)
    ///   for the same `app_id`. NEVER overwrites an open online Web App Mini App tab — if only an
    ///   online tab exists, a new Plugin tab is spawned alongside it so both run simultaneously.
    /// - `NewTab`: ALWAYS spawns a fresh Plugin tab alongside existing tabs.
    /// - `SpecificTab(tid)`: replaces ONLY that exact tab inside `owner_chat_id` (fails closed
    ///   with `None` if `tid` does not exist in `owner_chat_id`).
    /// - `CurrentTab`: explicitly replaces the currently active Mini App / Plugin tab in
    ///   `owner_chat_id` (or spawns a new tab if none is active).
    pub(crate) fn launch_installed_fapp_offline_with_policy(
        &mut self,
        app_id: &str,
        target_chat_id: Option<u64>,
        policy: crate::views::app_shell::shell_state::MiniAppTabOpenPolicy,
        force_reload: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        use crate::views::app_shell::shell_state::MiniAppTabOpenPolicy;

        let host = self.ensure_fapp_host();
        self.miniapps.pending_launch_mode_choice = None;
        if host.get_installed(app_id).is_none() && host.get_hosted_installed(app_id).is_some() {
            return self.launch_installed_hosted_url_app_with_policy(app_id, policy, cx);
        }
        // Fail closed before altering UI panels if the `.fapp` is missing, quarantined, or tampered.
        if let Err(err) = host.prepare_offline_launch(app_id) {
            let msg = format!("无法启动插件 {app_id}: {err}");
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 4_000, cx);
            cx.notify();
            return None;
        }

        let captured_active_chat = self.ensure_active_side_panel_chat_bound(cx);
        let launch_in_background_chat = target_chat_id.is_some()
            && captured_active_chat.is_some()
            && target_chat_id != captured_active_chat;
        let owner_chat_id = if launch_in_background_chat {
            target_chat_id
        } else {
            captured_active_chat
        };
        if !launch_in_background_chat {
            self.prepare_side_panel_for_standalone_miniapp(cx);
        }

        let installed_rec = host.get_installed(app_id);
        let slug_hint = installed_rec
            .as_ref()
            .map(|r| r.slug.clone())
            .unwrap_or_default();
        let plugin_companion_bot_id =
            self.resolve_plugin_companion_bot_id(app_id, installed_rec.as_ref());

        // Policy branch A: `ReuseSameKindOrNew` -> ONLY reuse an already-open OFFLINE `.fapp` tab
        // for the same `app_id`. Never clobber an open online Mini App tab!
        if matches!(policy, MiniAppTabOpenPolicy::ReuseSameKindOrNew) {
            let mut restored_target: Option<(
                String,
                gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>,
            )> = None;

            // 1. Reuse floating window in owner chat if already open in offline mode for this `app_id`.
            if let Some(cid) = owner_chat_id {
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
                    if !launch_in_background_chat {
                        if let Some(fw) = self
                            .floating_tabs
                            .windows
                            .iter_mut()
                            .find(|w| w.id == win_id)
                        {
                            fw.collapsed = false;
                        }
                        self.floating_tabs.bring_to_front(&win_id);
                        self.miniapps.miniapp_overlay = Some(ov.clone());
                        self.miniapps.is_miniapp_minimized = false;
                        self.bring_floating_window_native_front(&win_id, cx);
                    }
                    restored_target = Some((win_id, ov));
                }
            }

            // 2. Reuse existing docked right-sidebar tab in owner chat if already running offline for this `app_id`.
            if restored_target.is_none() {
                let matched_tab = if launch_in_background_chat {
                    owner_chat_id.and_then(|cid| {
                        self.bot_fusion.side_panel_for_chat(cid).and_then(|sp| {
                            sp.miniapp_tabs
                                .iter()
                                .find(|t| {
                                    t.webview.read(cx).fapp_offline_mode
                                        && (t.app_id.as_deref() == Some(app_id)
                                            || t.webview.read(cx).active_fapp_id.as_deref()
                                                == Some(app_id))
                                })
                                .map(|t| (t.instance_id.clone(), t.webview.clone()))
                        })
                    })
                } else {
                    self.bot_fusion
                        .side_panel
                        .miniapp_tabs
                        .iter()
                        .find(|t| {
                            t.webview.read(cx).fapp_offline_mode
                                && (t.app_id.as_deref() == Some(app_id)
                                    || t.webview.read(cx).active_fapp_id.as_deref() == Some(app_id))
                        })
                        .map(|t| (t.instance_id.clone(), t.webview.clone()))
                };
                if let Some((inst_id, ov)) = matched_tab {
                    if !launch_in_background_chat {
                        self.miniapps.miniapp_overlay = Some(ov.clone());
                        self.miniapps.is_miniapp_minimized = false;
                        self.select_side_panel_miniapp_tab(inst_id.clone(), cx);
                    }
                    restored_target = Some((inst_id, ov));
                }
            }

            if let Some((resolved_tab_id, restored)) = restored_target {
                if force_reload {
                    let prev_bot_id = restored.read(cx).bot_id;
                    let reload_res = restored.update(cx, |wv, wv_cx| {
                        wv.host_tab_id = Some(resolved_tab_id.clone());
                        let res = wv.load_fapp_offline(Arc::clone(&host), app_id);
                        if res.is_ok() {
                            let companion_bid = if prev_bot_id > 0 {
                                Some(prev_bot_id as i64)
                            } else {
                                plugin_companion_bot_id.map(|id| id as i64)
                            };
                            if let Some(bid) = companion_bid {
                                wv.set_fapp_companion_bot_id(bid);
                            }
                            wv.reload_webview();
                        }
                        wv_cx.notify();
                        res
                    });
                    if let Ok(spec) = reload_res {
                        self.bot_fusion.for_each_side_panel_mut(|_cid, sp| {
                            for tab in &mut sp.miniapp_tabs {
                                if tab.instance_id == resolved_tab_id
                                    || tab.app_id.as_deref() == Some(app_id)
                                {
                                    tab.app_title = spec.name.clone();
                                    tab.url = spec.entry_uri.clone();
                                }
                            }
                        });
                        for fw in &mut self.floating_tabs.windows {
                            if let FloatingTabContent::MiniApp(ref mut tab) = fw.content {
                                if fw.id == resolved_tab_id
                                    || tab.app_id.as_deref() == Some(app_id)
                                {
                                    tab.app_title = spec.name.clone();
                                    tab.url = spec.entry_uri.clone();
                                }
                            }
                        }
                        self.miniapps.fapp_status_notice = Some(format!(
                            "已热重载本地插件 {} v{}",
                            spec.name, spec.version
                        ));
                    }
                }
                let (ov_bot, ov_short) = {
                    let w = restored.read(cx);
                    (
                        w.bot_username.trim().trim_start_matches('@').to_string(),
                        w.current_short_name(),
                    )
                };
                let queued_cmds = self.take_matching_pending_webmcp_commands_for_fapp_tab(
                    &ov_bot,
                    &ov_short,
                    app_id,
                    &slug_hint,
                    Some(&resolved_tab_id),
                );
                restored.update(cx, |w, wcx| {
                    w.host_tab_id = Some(resolved_tab_id.clone());
                    w.is_open = true;
                    w.is_floating_pip = false;
                    w.disclaimer_accepted = true;
                    if launch_in_background_chat {
                        w.hide_native_webview();
                    }
                    for cmd in queued_cmds {
                        w.dispatch_webmcp_command(cmd);
                    }
                    wcx.notify();
                });
                self.sync_local_miniapp_bridge_snapshot(cx);
                self.persist_workspace_tab_session_now(cx);
                cx.notify();
                return Some(resolved_tab_id);
            }
        }

        // Policy branch B: Explicit `SpecificTab(tid)` or `CurrentTab` -> replace ONLY that
        // caller-selected tab in-place (preserving floating/docked host and `host_tab_id`).
        let explicit_replace_target: Option<(
            bool,
            String,
            gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>,
        )> = match &policy {
            MiniAppTabOpenPolicy::SpecificTab(target_tid) => {
                let found = self.find_miniapp_tab_by_id(owner_chat_id, target_tid, cx);
                if found.is_none() {
                    let msg = format!("未找到目标标签页 '{target_tid}'，无法在该标签页打开插件");
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    if !launch_in_background_chat {
                        self.show_toast(msg, 3_500, cx);
                    }
                    cx.notify();
                    return None;
                }
                found
            }
            MiniAppTabOpenPolicy::CurrentTab => {
                let docked_active = if launch_in_background_chat {
                    owner_chat_id.and_then(|cid| {
                        self.bot_fusion
                            .side_panel_for_chat(cid)
                            .and_then(|sp| sp.active_miniapp_tab())
                            .map(|t| (false, t.instance_id.clone(), t.webview.clone()))
                    })
                } else {
                    self.bot_fusion
                        .side_panel
                        .active_miniapp_tab()
                        .map(|t| (false, t.instance_id.clone(), t.webview.clone()))
                };
                docked_active.or_else(|| {
                    owner_chat_id.and_then(|cid| {
                        self.floating_tabs
                            .windows_for_chat(cid)
                            .into_iter()
                            .rev()
                            .find_map(|fw| match &fw.content {
                                FloatingTabContent::MiniApp(tab) => {
                                    Some((true, fw.id.clone(), tab.webview.clone()))
                                }
                                _ => None,
                            })
                    })
                })
            }
            MiniAppTabOpenPolicy::ReuseSameKindOrNew | MiniAppTabOpenPolicy::NewTab => None,
        };

        if let Some((is_floating, host_id, existing_ov)) = explicit_replace_target {
            let (prev_mode, prev_source_chat, prev_bot_id, prev_bot_un, prev_short, already_same_offline) = {
                let w = existing_ov.read(cx);
                let same_offline = w.fapp_offline_mode
                    && w.active_fapp_id
                        .as_deref()
                        .is_some_and(|aid| aid.eq_ignore_ascii_case(app_id));
                (
                    w.presentation_mode,
                    w.source_chat_id,
                    w.bot_id,
                    w.bot_username.trim().trim_start_matches('@').to_string(),
                    w.current_short_name(),
                    same_offline,
                )
            };
            if already_same_offline && !force_reload {
                if !launch_in_background_chat {
                    if is_floating {
                        if let Some(fw) = self
                            .floating_tabs
                            .windows
                            .iter_mut()
                            .find(|w| w.id == host_id)
                        {
                            fw.collapsed = false;
                        }
                        self.floating_tabs.bring_to_front(&host_id);
                        self.miniapps.miniapp_overlay = Some(existing_ov.clone());
                        self.miniapps.is_miniapp_minimized = false;
                        self.bring_floating_window_native_front(&host_id, cx);
                    } else {
                        self.miniapps.miniapp_overlay = Some(existing_ov.clone());
                        self.miniapps.is_miniapp_minimized = false;
                        self.select_side_panel_miniapp_tab(host_id.clone(), cx);
                    }
                }
                let queued_cmds = self.take_matching_pending_webmcp_commands_for_fapp_tab(
                    &prev_bot_un,
                    &prev_short,
                    app_id,
                    &slug_hint,
                    Some(&host_id),
                );
                existing_ov.update(cx, |w, wcx| {
                    w.host_tab_id = Some(host_id.clone());
                    w.is_open = true;
                    w.is_floating_pip = false;
                    w.disclaimer_accepted = true;
                    if launch_in_background_chat {
                        w.hide_native_webview();
                    }
                    for cmd in queued_cmds {
                        w.dispatch_webmcp_command(cmd);
                    }
                    wcx.notify();
                });
                self.sync_local_miniapp_bridge_snapshot(cx);
                self.persist_workspace_tab_session_now(cx);
                cx.notify();
                return Some(host_id);
            }

            let companion_bid = if prev_bot_id > 0 {
                Some(prev_bot_id as i64)
            } else {
                plugin_companion_bot_id.map(|id| id as i64)
            };
            let (transition_res, prev_queued) = existing_ov.update(cx, |wv, wv_cx| {
                let prev_cmds = wv.take_pending_webmcp_commands();
                wv.host_tab_id = Some(host_id.clone());
                let res = wv.load_fapp_offline(Arc::clone(&host), app_id);
                if res.is_ok() {
                    wv.presentation_mode = prev_mode;
                    wv.source_chat_id = prev_source_chat.or_else(|| owner_chat_id.map(|id| id as i64));
                    if let Some(bid) = companion_bid {
                        wv.set_fapp_companion_bot_id(bid);
                    }
                    if launch_in_background_chat {
                        wv.hide_native_webview();
                    }
                }
                wv_cx.notify();
                (res, prev_cmds)
            });
            match transition_res {
                Ok(spec) => {
                    let target_eid = existing_ov.entity_id();
                    if is_floating {
                        for fw in &mut self.floating_tabs.windows {
                            if fw.id == host_id {
                                if let FloatingTabContent::MiniApp(ref mut tab) = fw.content {
                                    tab.app_id = Some(spec.app_id.clone());
                                    tab.app_title = spec.name.clone();
                                    tab.url = spec.entry_uri.clone();
                                    if !spec.compat_bot_username.trim().is_empty() {
                                        tab.bot_username = spec.compat_bot_username.clone();
                                    }
                                    if !spec.compat_short_name.trim().is_empty() {
                                        tab.short_name = spec.compat_short_name.clone();
                                    }
                                }
                                if !launch_in_background_chat {
                                    fw.collapsed = false;
                                }
                            }
                        }
                        if !launch_in_background_chat {
                            self.floating_tabs.bring_to_front(&host_id);
                            self.miniapps.miniapp_overlay = Some(existing_ov.clone());
                            self.miniapps.is_miniapp_minimized = false;
                            self.bring_floating_window_native_front(&host_id, cx);
                        }
                    } else {
                        self.bot_fusion.for_each_side_panel_mut(|_cid, sp| {
                            for tab in &mut sp.miniapp_tabs {
                                if tab.webview.entity_id() == target_eid {
                                    tab.app_id = Some(spec.app_id.clone());
                                    tab.app_title = spec.name.clone();
                                    tab.url = spec.entry_uri.clone();
                                    if !spec.compat_bot_username.trim().is_empty() {
                                        tab.bot_username = spec.compat_bot_username.clone();
                                    }
                                    if !spec.compat_short_name.trim().is_empty() {
                                        tab.short_name = spec.compat_short_name.clone();
                                    }
                                }
                            }
                        });
                        if launch_in_background_chat {
                            if let Some(bg_cid) = owner_chat_id {
                                if let Some(sp) = self.bot_fusion.side_panel_by_chat.get_mut(&bg_cid)
                                {
                                    sp.select_miniapp_tab(&host_id);
                                }
                            }
                        } else {
                            self.miniapps.miniapp_overlay = Some(existing_ov.clone());
                            self.miniapps.is_miniapp_minimized = false;
                            self.select_side_panel_miniapp_tab(host_id.clone(), cx);
                        }
                    }
                    let mut queued_cmds = prev_queued;
                    queued_cmds.extend(self.take_matching_pending_webmcp_commands_for_fapp_tab(
                        &spec.compat_bot_username,
                        &spec.compat_short_name,
                        &spec.app_id,
                        &spec.slug,
                        Some(&host_id),
                    ));
                    if !prev_bot_un.is_empty()
                        && (!prev_bot_un.eq_ignore_ascii_case(&spec.compat_bot_username)
                            || !prev_short.eq_ignore_ascii_case(&spec.compat_short_name))
                    {
                        queued_cmds.extend(self.take_matching_pending_webmcp_commands_for_fapp_tab(
                            &prev_bot_un,
                            &prev_short,
                            &spec.app_id,
                            &spec.slug,
                            Some(&host_id),
                        ));
                    }
                    if !queued_cmds.is_empty() {
                        existing_ov.update(cx, |wv, wv_cx| {
                            wv.disclaimer_accepted = true;
                            wv.is_open = true;
                            wv.is_floating_pip = false;
                            if launch_in_background_chat {
                                wv.hide_native_webview();
                            }
                            for cmd in queued_cmds {
                                wv.dispatch_webmcp_command(cmd);
                            }
                            wv_cx.notify();
                        });
                    }
                    if !launch_in_background_chat {
                        self.miniapps.fapp_status_notice =
                            Some(format!("已在当前标签页打开插件 {} v{}", spec.name, spec.version));
                        self.sync_unified_side_panel_flags(cx);
                        self.reconcile_chat_scoped_toasts(cx);
                    }
                    self.sync_floating_counts_to_sidebar(cx);
                    self.sync_local_miniapp_bridge_snapshot(cx);
                    self.persist_workspace_tab_session_now(cx);
                    cx.notify();
                    return Some(host_id);
                }
                Err(err) => {
                    let msg = format!("无法打开插件 {app_id}: {err}");
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    if !launch_in_background_chat {
                        self.show_toast(msg, 4_000, cx);
                    }
                    cx.notify();
                    return None;
                }
            }
        }

        // 3. Spawn a first-class right-sidebar Plugin tab (`MiniAppPresentationMode::SidePanel`)
        // alongside any open online Mini App tabs (zero overwriting!).
        let instance_id = self.bot_fusion.alloc_miniapp_instance_id();
        let fresh = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
        let launch_res = fresh.update(cx, |wv, wv_cx| {
            wv.host_tab_id = Some(instance_id.clone());
            let res = wv.load_fapp_offline(Arc::clone(&host), app_id);
            wv.presentation_mode = MiniAppPresentationMode::SidePanel;
            wv.source_chat_id = owner_chat_id.map(|id| id as i64);
            if res.is_ok() {
                if let Some(bid) = plugin_companion_bot_id {
                    wv.set_fapp_companion_bot_id(bid as i64);
                }
            }
            if launch_in_background_chat {
                wv.hide_native_webview();
            }
            wv_cx.notify();
            res
        });
        match launch_res {
            Ok(spec) => {
                let tab = SidePanelMiniAppTab {
                    instance_id: instance_id.clone(),
                    bot_username: spec.compat_bot_username.clone(),
                    short_name: spec.compat_short_name.clone(),
                    app_title: spec.name.clone(),
                    url: spec.entry_uri.clone(),
                    app_id: Some(spec.app_id.clone()),
                    source_chat_id: owner_chat_id,
                    webview: fresh.clone(),
                };
                if launch_in_background_chat {
                    if let Some(bg_cid) = owner_chat_id {
                        self.hydrate_deferred_chat_into_parked_if_needed(bg_cid, cx);
                        let sp = self.bot_fusion.side_panel_for_chat_mut(bg_cid);
                        if !sp.user_resized_width
                            && sp.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
                        {
                            sp.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
                        }
                        sp.open_miniapp_tab(tab);
                    }
                } else {
                    self.bot_fusion.side_panel.open_miniapp_tab(tab);
                    self.select_side_panel_miniapp_tab(instance_id.clone(), cx);
                }
                let queued_cmds = self.take_matching_pending_webmcp_commands_for_fapp_tab(
                    &spec.compat_bot_username,
                    &spec.compat_short_name,
                    &spec.app_id,
                    &spec.slug,
                    Some(&instance_id),
                );
                if !queued_cmds.is_empty() {
                    fresh.update(cx, |wv, wv_cx| {
                        wv.disclaimer_accepted = true;
                        wv.is_open = true;
                        wv.is_floating_pip = false;
                        if launch_in_background_chat {
                            wv.hide_native_webview();
                        }
                        for cmd in queued_cmds {
                            wv.dispatch_webmcp_command(cmd);
                        }
                        wv_cx.notify();
                    });
                }
                if !launch_in_background_chat {
                    self.miniapps.miniapp_overlay = Some(fresh);
                    self.miniapps.is_miniapp_minimized = false;
                    self.miniapps.fapp_status_notice =
                        Some(format!("已打开插件 {} v{}", spec.name, spec.version));
                    self.sync_unified_side_panel_flags(cx);
                    self.reconcile_chat_scoped_toasts(cx);
                }
                self.sync_floating_counts_to_sidebar(cx);
                self.sync_local_miniapp_bridge_snapshot(cx);
                self.persist_workspace_tab_session_now(cx);
                cx.notify();
                Some(instance_id)
            }
            Err(err) => {
                let msg = format!("无法启动插件 {app_id}: {err}");
                self.miniapps.fapp_status_notice = Some(msg.clone());
                if !launch_in_background_chat {
                    self.show_toast(msg, 4_000, cx);
                }
                cx.notify();
                None
            }
        }
    }

    /// Opens a validated [`DesktopHostedLaunchPlan`] into a right-sidebar `SidePanelMiniAppTab`
    /// with strict per-app storage isolation, zero host JS bridge injection (for third-party sites),
    /// and a non-spoofable Host Origin Chrome Bar.
    pub fn open_hosted_launch_plan_in_side_panel(
        &mut self,
        plan: &DesktopHostedLaunchPlan,
        cx: &mut Context<Self>,
    ) {
        let _ = self.open_hosted_launch_plan_in_side_panel_with_policy(
            plan,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            cx,
        );
    }

    /// Policy-aware variant of [`Self::open_hosted_launch_plan_in_side_panel`] ensuring online
    /// `hostedUrl` Mini Apps never match or overwrite offline `.fapp` Plugin tabs.
    pub fn open_hosted_launch_plan_in_side_panel_with_policy(
        &mut self,
        plan: &DesktopHostedLaunchPlan,
        policy: crate::views::app_shell::shell_state::MiniAppTabOpenPolicy,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        use crate::views::app_shell::shell_state::{MiniAppTabOpenPolicy, MiniAppTabRuntimeFilter};

        if matches!(policy, MiniAppTabOpenPolicy::ReuseSameKindOrNew)
            && self.try_restore_running_miniapp_by_app_id_filtered(
                &plan.app_id,
                MiniAppTabRuntimeFilter::OnlineMiniAppOnly,
                cx,
            )
        {
            return self
                .find_miniapp_entity_for_app_id_filtered(
                    self.stage.read(cx).active_chat_id,
                    &plan.app_id,
                    MiniAppTabRuntimeFilter::OnlineMiniAppOnly,
                    cx,
                )
                .and_then(|ov| ov.read(cx).host_tab_id.clone());
        }
        self.prepare_side_panel_for_standalone_miniapp(cx);
        let active_chat_id = self.ensure_active_side_panel_chat_bound(cx);

        // Handle explicit tab replacement if requested.
        let explicit_target = match &policy {
            MiniAppTabOpenPolicy::SpecificTab(tid) => {
                let found = self.find_miniapp_tab_by_id(active_chat_id, tid, cx);
                if found.is_none() {
                    self.show_toast(format!("未找到目标标签页 '{tid}'"), 3_000, cx);
                    return None;
                }
                found
            }
            MiniAppTabOpenPolicy::CurrentTab => self
                .bot_fusion
                .side_panel
                .active_miniapp_tab()
                .map(|t| (false, t.instance_id.clone(), t.webview.clone())),
            MiniAppTabOpenPolicy::ReuseSameKindOrNew | MiniAppTabOpenPolicy::NewTab => None,
        };

        if let Some((is_floating, host_id, existing_ov)) = explicit_target {
            let prev_mode = existing_ov.read(cx).presentation_mode;
            existing_ov.update(cx, |wv, wv_cx| {
                wv.host_tab_id = Some(host_id.clone());
                wv.load_hosted_url_plan(plan);
                wv.presentation_mode = prev_mode;
                wv.source_chat_id = active_chat_id.map(|id| id as i64);
                wv_cx.notify();
            });
            let target_eid = existing_ov.entity_id();
            if is_floating {
                for fw in &mut self.floating_tabs.windows {
                    if fw.id == host_id {
                        if let FloatingTabContent::MiniApp(ref mut tab) = fw.content {
                            tab.bot_username.clear();
                            tab.short_name = plan.slug.clone();
                            tab.app_title = plan.title.clone();
                            tab.url = plan.launch_url.clone();
                            tab.app_id = Some(plan.app_id.clone());
                        }
                        fw.collapsed = false;
                    }
                }
                self.floating_tabs.bring_to_front(&host_id);
                self.bring_floating_window_native_front(&host_id, cx);
            } else {
                self.bot_fusion.for_each_side_panel_mut(|_cid, sp| {
                    for tab in &mut sp.miniapp_tabs {
                        if tab.webview.entity_id() == target_eid {
                            tab.bot_username.clear();
                            tab.short_name = plan.slug.clone();
                            tab.app_title = plan.title.clone();
                            tab.url = plan.launch_url.clone();
                            tab.app_id = Some(plan.app_id.clone());
                        }
                    }
                });
                self.select_side_panel_miniapp_tab(host_id.clone(), cx);
            }
            self.miniapps.miniapp_overlay = Some(existing_ov);
            self.miniapps.is_miniapp_minimized = false;
            self.sync_unified_side_panel_flags(cx);
            self.sync_floating_counts_to_sidebar(cx);
            self.sync_local_miniapp_bridge_snapshot(cx);
            self.reconcile_chat_scoped_toasts(cx);
            self.persist_workspace_tab_session_now(cx);
            cx.notify();
            return Some(host_id);
        }

        let instance_id = self.bot_fusion.alloc_miniapp_instance_id();
        let fresh = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
        fresh.update(cx, |wv, wv_cx| {
            wv.host_tab_id = Some(instance_id.clone());
            wv.load_hosted_url_plan(plan);
            wv.presentation_mode = MiniAppPresentationMode::SidePanel;
            wv.source_chat_id = active_chat_id.map(|id| id as i64);
            wv_cx.notify();
        });
        let tab = SidePanelMiniAppTab {
            instance_id: instance_id.clone(),
            bot_username: String::new(),
            short_name: plan.slug.clone(),
            app_title: plan.title.clone(),
            url: plan.launch_url.clone(),
            app_id: Some(plan.app_id.clone()),
            source_chat_id: active_chat_id,
            webview: fresh.clone(),
        };
        self.bot_fusion.side_panel.open_miniapp_tab(tab);
        self.select_side_panel_miniapp_tab(instance_id.clone(), cx);
        self.miniapps.miniapp_overlay = Some(fresh);
        self.miniapps.is_miniapp_minimized = false;
        self.miniapps.fapp_status_notice = Some(format!(
            "已打开在线小程序 {} ({})",
            plan.title, plan.canonical_origin
        ));
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.reconcile_chat_scoped_toasts(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
        Some(instance_id)
    }

    /// Launches an already-installed `hostedUrl` MiniApp by `app_id` into the right sidebar.
    pub fn launch_installed_hosted_url_app(&mut self, app_id: &str, cx: &mut Context<Self>) -> bool {
        self.launch_installed_hosted_url_app_with_policy(
            app_id,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            cx,
        )
        .is_some()
    }

    /// Policy-aware launcher for an installed `hostedUrl` online Mini App.
    pub fn launch_installed_hosted_url_app_with_policy(
        &mut self,
        app_id: &str,
        policy: crate::views::app_shell::shell_state::MiniAppTabOpenPolicy,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let host = self.ensure_fapp_host();
        match host.prepare_hosted_launch(app_id) {
            Ok(plan) => self.open_hosted_launch_plan_in_side_panel_with_policy(&plan, policy, cx),
            Err(err) => {
                let msg = format!("无法打开网页小程序 {app_id}: {err}");
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 4_000, cx);
                cx.notify();
                None
            }
        }
    }

    /// Validates, installs/updates locally, and launches a standalone `hostedUrl` MiniApp directly
    /// into the right-sidebar `SidePanelMiniAppTab` without requiring a companion bot or legacy `/launch`.
    pub fn launch_hosted_url_miniapp(
        &mut self,
        manifest: &FabushiAppManifestV1,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let plan = DesktopFappHost::build_hosted_launch_plan_from_manifest(manifest)?;
        let host = self.ensure_fapp_host();
        host.install_hosted_url_app(manifest)
            .map_err(|e| e.to_string())?;
        self.sync_fapp_contributions(cx);
        self.open_hosted_launch_plan_in_side_panel(&plan, cx);
        Ok(())
    }

    /// Launches a dual-track Official App Store item (`hostedUrl` OR `fappBundle`) directly into
    /// the right-sidebar `SidePanelMiniAppTab` (which can be dragged into any chat as a floating window).
    pub fn launch_store_miniapp_item(
        &mut self,
        item: &AppCatalogItemDto,
        cx: &mut Context<Self>,
    ) {
        match item.distribution_kind {
            ProtoDistributionKind::HostedUrl => match catalog_item_to_hosted_manifest(item) {
                Ok(manifest) => {
                    if let Err(err) = self.launch_hosted_url_miniapp(&manifest, cx) {
                        self.show_toast(format!("打开网页小程序失败: {err}"), 4_000, cx);
                        cx.notify();
                    }
                }
                Err(err) => {
                    self.show_toast(format!("无效的网页小程序配置: {err}"), 4_000, cx);
                    cx.notify();
                }
            },
            ProtoDistributionKind::FappBundle => {
                let host = self.ensure_fapp_host();
                let already_ready = host.get_installed(&item.id).is_some_and(|rec| {
                    rec.status == InstalledAppStatus::Active
                        && (item.version.trim().is_empty() || rec.version == item.version)
                });
                if already_ready {
                    let _ = self.launch_installed_fapp_offline(&item.id, cx);
                    return;
                }
                let app_id = item.id.clone();
                let version = item.version.clone();
                let client = Arc::clone(&self.client);
                let coordinator = DesktopFappSyncCoordinator::new(host);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = coordinator
                        .download_and_install_via_client(&client, &app_id, &version, false)
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        match res {
                            Ok(DesktopFappInstallResult::Installed(outcome)) => {
                                this.miniapps.pending_fapp_permission_diff = None;
                                this.sync_fapp_contributions(cx);
                                let _ = this.launch_installed_fapp_offline(&outcome.record.app_id, cx);
                            }
                            Ok(DesktopFappInstallResult::PendingPermissionDiff(gate)) => {
                                this.miniapps.pending_fapp_permission_diff = Some(gate);
                            }
                            Err(err) => {
                                this.show_toast(format!("下载并启动失败: {err}"), 4_000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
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

    /// Closes any currently open right-sidebar tab (active or parked), floating window, or legacy modal running `app_id` offline.
    fn close_running_offline_fapp_instances(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let active_side_ids: Vec<String> = self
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
        for inst_id in active_side_ids {
            self.close_side_panel_miniapp_tab(inst_id, cx);
        }
        let parked_side_ids: Vec<String> = self
            .bot_fusion
            .parked_side_panel_miniapp_tabs()
            .into_iter()
            .filter(|t| {
                t.webview.read(cx).fapp_offline_mode
                    && (t.app_id.as_deref() == Some(app_id)
                        || t.webview.read(cx).active_fapp_id.as_deref() == Some(app_id))
            })
            .map(|t| t.instance_id.clone())
            .collect();
        for inst_id in parked_side_ids {
            if let Some((_, tab)) = self.bot_fusion.detach_miniapp_tab_any_chat(&inst_id) {
                tab.webview.update(cx, |w, wcx| {
                    w.close();
                    wcx.notify();
                });
            }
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
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        if let Some(ov) = self.miniapps.miniapp_overlay.clone() {
            let matches_legacy = {
                let r = ov.read(cx);
                r.fapp_offline_mode && r.active_fapp_id.as_deref() == Some(app_id)
            };
            if matches_legacy {
                self.close_miniapp_entity(&ov, cx);
            }
        }
        self.persist_workspace_tab_session_now(cx);
    }

    /// Restores a verified installed offline `.fapp` Plugin tab by stable `app_id` without
    /// altering `active_panel`, firing toasts, or stealing native z-order over startup modals.
    /// Returns `None` cleanly if the plugin is uninstalled, quarantined, or fails integrity checks.
    pub(crate) fn restore_persisted_fapp_plugin_tab(
        &mut self,
        app_id: &str,
        preferred_instance_id: Option<&str>,
        owner_chat_id: Option<u64>,
        presentation_mode: MiniAppPresentationMode,
        hide_native: bool,
        cx: &mut Context<Self>,
    ) -> Option<SidePanelMiniAppTab> {
        let clean_app_id = app_id.trim();
        if clean_app_id.is_empty() {
            return None;
        }
        let host = self.ensure_fapp_host();
        if host.prepare_offline_launch(clean_app_id).is_err() {
            return None;
        }
        let installed_rec = host.get_installed(clean_app_id);
        let plugin_companion_bot_id =
            self.resolve_plugin_companion_bot_id(clean_app_id, installed_rec.as_ref());
        let instance_id = self
            .bot_fusion
            .reserve_miniapp_instance_id(preferred_instance_id);
        let fresh = self.spawn_miniapp_webview_entity(presentation_mode, cx);
        let initial_hide = hide_native || self.has_browser_visual_occlusion_overlay(cx);
        let launch_res = fresh.update(cx, |wv, wv_cx| {
            wv.host_tab_id = Some(instance_id.clone());
            let res = wv.load_fapp_offline(Arc::clone(&host), clean_app_id);
            wv.presentation_mode = presentation_mode;
            wv.source_chat_id = owner_chat_id.map(|id| id as i64);
            if res.is_ok() {
                if let Some(bid) = plugin_companion_bot_id {
                    wv.set_fapp_companion_bot_id(bid as i64);
                }
            }
            wv.apply_restored_hidden_state(initial_hide);
            wv_cx.notify();
            res
        });
        let spec = launch_res.ok()?;
        Some(SidePanelMiniAppTab {
            instance_id,
            bot_username: spec.compat_bot_username,
            short_name: spec.compat_short_name,
            app_title: spec.name,
            url: spec.entry_uri,
            app_id: Some(spec.app_id),
            source_chat_id: owner_chat_id,
            webview: fresh,
        })
    }

    /// Restores an installed `hostedUrl` online Mini App tab by stable `app_id` without
    /// altering `active_panel`, firing toasts, or stealing native z-order over startup modals.
    /// Returns `None` cleanly if the hosted app is no longer installed.
    pub(crate) fn restore_persisted_hosted_url_tab(
        &mut self,
        app_id: &str,
        persisted_url: Option<&str>,
        preferred_instance_id: Option<&str>,
        owner_chat_id: Option<u64>,
        presentation_mode: MiniAppPresentationMode,
        hide_native: bool,
        cx: &mut Context<Self>,
    ) -> Option<SidePanelMiniAppTab> {
        let clean_app_id = app_id.trim();
        if clean_app_id.is_empty() {
            return None;
        }
        let host = self.ensure_fapp_host();
        let mut plan = host.prepare_hosted_launch(clean_app_id).ok()?;
        if let Some(live_url) = persisted_url
            .map(str::trim)
            .filter(|u| crate::views::app_shell::tab_session_store::is_safe_http_url(u))
        {
            let allowed = crate::components::bots::bot_attach_web_view::evaluate_hosted_navigation_policy(
                live_url,
                true,
                &plan.allowed_nav_origins,
            ) == crate::components::bots::bot_attach_web_view::HostedNavDecision::AllowInWebView;
            if allowed {
                plan.launch_url = live_url.to_string();
            }
        }
        let instance_id = self
            .bot_fusion
            .reserve_miniapp_instance_id(preferred_instance_id);
        let fresh = self.spawn_miniapp_webview_entity(presentation_mode, cx);
        let initial_hide = hide_native || self.has_browser_visual_occlusion_overlay(cx);
        fresh.update(cx, |wv, wv_cx| {
            wv.host_tab_id = Some(instance_id.clone());
            wv.load_hosted_url_plan(&plan);
            wv.presentation_mode = presentation_mode;
            wv.source_chat_id = owner_chat_id.map(|id| id as i64);
            wv.apply_restored_hidden_state(initial_hide);
            wv_cx.notify();
        });
        Some(SidePanelMiniAppTab {
            instance_id,
            bot_username: String::new(),
            short_name: plan.slug,
            app_title: plan.title,
            url: plan.launch_url,
            app_id: Some(plan.app_id),
            source_chat_id: owner_chat_id,
            webview: fresh,
        })
    }

    /// Pushes a lightweight `host.stateInvalidated` event ONLY to already-open offline
    /// `BotAttachWebView` instances matching `evt.app_id` (active side panel, parked side panels,
    /// floating windows, and legacy modal — deduplicated by entity ID) after Tier-1 Headless WASM
    /// mutates shared SQLite `AppStorageStore` state.
    ///
    /// Strictly zero-focus-steal and never launches a WebView when none is open.
    pub fn notify_open_offline_fapp_state_invalidated(
        &mut self,
        evt: crate::views::app_shell::shell_state::LocalFappStateInvalidation,
        cx: &mut Context<Self>,
    ) -> usize {
        if let Some(ref summary) = evt.state_summary {
            let key = crate::views::app_shell::shell_state::miniapp_cache_key(
                &evt.bot_username,
                &evt.short_name,
            );
            if !key.trim().is_empty() && key != "/" {
                self.miniapps
                    .live_state_summaries
                    .insert(key.clone(), summary.clone());
                self.miniapps
                    .local_bridge_state
                    .write()
                    .live_state_summaries
                    .insert(key, summary.clone());
            }
        }

        let payload = serde_json::json!({
            "appId": evt.app_id,
            "source": "headless_wasm",
            "tool": evt.tool_name,
            "mutatedKeys": evt.mutated_keys,
            "revision": evt.revision,
            "timestampMs": chrono::Utc::now().timestamp_millis(),
        });

        let mut targets = Vec::new();
        {
            let mut seen_entities = std::collections::HashSet::new();
            let mut maybe_collect =
                |ov: &gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>,
                 tab_app_id: Option<&str>| {
                    if !seen_entities.insert(ov.entity_id()) {
                        return;
                    }
                    let r = ov.read(cx);
                    if r.fapp_offline_mode
                        && !r.hosted_url_mode
                        && (r.active_fapp_id.as_deref() == Some(evt.app_id.as_str())
                            || tab_app_id == Some(evt.app_id.as_str()))
                    {
                        targets.push(ov.clone());
                    }
                };

            for tab in &self.bot_fusion.side_panel.miniapp_tabs {
                maybe_collect(&tab.webview, tab.app_id.as_deref());
            }
            for tab in self.bot_fusion.parked_side_panel_miniapp_tabs() {
                maybe_collect(&tab.webview, tab.app_id.as_deref());
            }
            for fw in &self.floating_tabs.windows {
                if let FloatingTabContent::MiniApp(ref tab) = fw.content {
                    maybe_collect(&tab.webview, tab.app_id.as_deref());
                }
            }
            if let Some(ref ov) = self.miniapps.miniapp_overlay {
                maybe_collect(ov, None);
            }
        }

        let mut notified = 0usize;
        for ov in targets {
            let delivered = ov.update(cx, |w, wcx| {
                let ok = w.notify_fapp_state_invalidated(&payload, evt.state_summary.as_ref());
                if ok {
                    wcx.notify();
                }
                ok
            });
            if delivered {
                notified += 1;
            }
        }
        notified
    }

    /// Executes a Desktop `.fapp` management action (Launch Offline/Online, A/B Rollback, Re-enable, Uninstall, Gate).
    pub fn handle_fapp_manage_action(&mut self, action: FappManageAction, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        match action {
            FappManageAction::LaunchOffline { app_id } => {
                let _ = self.launch_installed_fapp_offline(&app_id, cx);
            }
            FappManageAction::LaunchOfflineNewTab { app_id } => {
                let _ = self.launch_installed_fapp_offline_new_tab(&app_id, cx);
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
            FappManageAction::Disable { app_id } => match host.disable_app(&app_id) {
                Ok(rec) => {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    let msg = if is_zh {
                        format!("已停用插件 {}", rec.name)
                    } else {
                        format!("Plugin disabled: {}", rec.name)
                    };
                    self.miniapps.fapp_status_notice = Some(msg.clone());
                    self.show_toast(msg, 3_500, cx);
                    self.sync_fapp_contributions(cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                Err(err) => {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    let msg = if is_zh {
                        format!("停用插件失败: {err}")
                    } else {
                        format!("Failed to disable plugin: {err}")
                    };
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
                let fapp_rec = host.get_installed(&app_id);
                let hosted_rec = if fapp_rec.is_none() {
                    host.get_hosted_installed(&app_id)
                } else {
                    None
                };
                let is_hosted_only = hosted_rec.is_some();
                let display_name = fapp_rec
                    .as_ref()
                    .map(|r| r.name.clone())
                    .or_else(|| hosted_rec.as_ref().map(|r| r.name.clone()))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| app_id.clone());
                if !is_hosted_only {
                    self.close_running_offline_fapp_instances(&app_id, cx);
                }
                match host.uninstall_app(&app_id, purge_data) {
                    Ok(true) => {
                        self.miniapps.installed_miniapps.retain(|e| {
                            if e.app_id == app_id {
                                return !is_hosted_only && !is_fabushi_app_uri(&e.web_url);
                            }
                            if let Some(ref hrec) = hosted_rec {
                                let is_botless = crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                                    &e.bot_username,
                                )
                                .is_none();
                                if is_botless
                                    && (e.short_name.eq_ignore_ascii_case(&hrec.slug)
                                        || browser_policy::destination_origin(&e.web_url)
                                            .is_some_and(|o| {
                                                o.eq_ignore_ascii_case(&hrec.canonical_origin)
                                            }))
                                {
                                    return false;
                                }
                            }
                            true
                        });
                        if is_hosted_only {
                            self.miniapps.catalog_miniapps.retain(|e| {
                                if e.app_id == app_id
                                    && crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                                        &e.bot_username,
                                    )
                                    .is_none()
                                {
                                    return false;
                                }
                                true
                            });
                        }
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
                        let msg = if is_hosted_only {
                            format!("已移除网页快捷方式「{display_name}」")
                        } else if purge_data {
                            format!("已卸载插件 {display_name} 并清除本地数据")
                        } else {
                            format!("已卸载插件 {display_name}")
                        };
                        self.miniapps.fapp_status_notice = Some(msg.clone());
                        self.show_toast(msg, 3_500, cx);
                        self.sync_fapp_contributions(cx);
                    }
                    Ok(false) => {
                        self.sync_fapp_contributions(cx);
                    }
                    Err(err) => {
                        let msg = if is_hosted_only {
                            format!("移除快捷方式失败: {err}")
                        } else {
                            format!("卸载失败: {err}")
                        };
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

    /// Handles outbound `fabushi.host.v1` and hosted-app chrome shell actions forwarded from `BotAttachWebView`.
    pub fn handle_fapp_shell_action(&mut self, action: HostShellAction, cx: &mut Context<Self>) {
        match action.method.as_str() {
            "chat.sendCard" | "chat.sendData" => {
                self.dispatch_fapp_chat_action(&action, cx);
            }
            "workflow.trigger" => {
                self.dispatch_fapp_workflow_trigger(&action, cx);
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
            "host.reportHostedApp" => {
                let app_id = action.app_id.trim().to_string();
                let origin = action
                    .payload
                    .get("origin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let url = action
                    .payload
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if app_id.is_empty() {
                    self.show_toast("无法举报：缺少应用 ID", 3_000, cx);
                    return;
                }
                let client = Arc::clone(&self.client);
                let req = ReportAppRequest {
                    reason: "user_reported_from_webview".to_string(),
                    detail: Some(format!(
                        "Reported from Desktop Origin Chrome Bar (origin={origin}, url={url})"
                    )),
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = client.report_fapp_app(&app_id, &req).await;
                    let _ = weak.update(app, |this, cx| {
                        match res {
                            Ok(resp) => {
                                let msg = if resp.quarantined {
                                    format!("已提交举报，{app_id} 已触发自动隔离审查")
                                } else {
                                    format!("已提交对 {app_id} 的举报，感谢反馈")
                                };
                                this.miniapps.fapp_status_notice = Some(msg.clone());
                                this.show_toast(msg, 3_500, cx);
                            }
                            Err(err) => {
                                this.show_toast(format!("提交举报失败: {err}"), 4_000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            "host.openAuthScopeConsent" => {
                self.open_auth_scope_consent_from_action(&action, cx);
            }
            "host.openPaymentSheet" => {
                self.open_payment_sheet_from_rpc_action(&action, cx);
            }
            "host.openInvoice" => {
                self.open_payment_sheet_from_invoice_action(&action, cx);
            }
            _ => {}
        }
    }

    /// Dispatches a `.fapp` `chat.sendCard` or `chat.sendData` shell action through the real
    /// authenticated messaging / MiniApp action pipeline, failing honestly when unauthenticated,
    /// missing a target chat, or encountering a server error.
    fn dispatch_fapp_chat_action(&mut self, action: &HostShellAction, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            let msg = "请先登录并打开对话后再发送".to_string();
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 3_500, cx);
            return;
        };

        let installed = self
            .miniapps
            .fapp_host
            .as_ref()
            .and_then(|host| host.get_installed(&action.app_id));
        let (bot_username, short_name, app_name) = match installed {
            Some(ref rec) => {
                let (bot, short) = sanitized_fapp_compat_bot_and_short(rec);
                (bot, short, rec.name.clone())
            }
            None => (String::new(), String::new(), action.app_id.clone()),
        };
        let target_chat_id = action
            .payload
            .get("chatId")
            .or_else(|| action.payload.get("chat_id"))
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
            .map(|id| id as u64)
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            });

        if action.method == "chat.sendCard" {
            let Some(card_text) = format_fapp_chat_card_message(&app_name, &action.payload) else {
                let msg = "无法发送卡片：缺少有效内容".to_string();
                self.miniapps.fapp_status_notice = Some(msg.clone());
                self.show_toast(msg, 3_000, cx);
                return;
            };
            if let Some(cid) = target_chat_id {
                let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                let msg_req = RichSendMessageRequest {
                    chat_id: cid as i64,
                    text: Some(card_text.clone()),
                    content: Some(MessageContent::plain_text(card_text)),
                    client_nonce: Some(fence.client.next_client_nonce()),
                    skip_server_bot_reply,
                    ..Default::default()
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .send_message_durable_with_token(&fence.token, fence.client_epoch, msg_req)
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        if !fence.is_valid(this) {
                            return;
                        }
                        match res {
                            Ok(_) => {
                                if this.stage.read(cx).active_chat_id == Some(cid) {
                                    this.load_historical_messages(cid, cx);
                                }
                                this.refresh_chats(cx);
                                let msg = "已发送卡片至当前对话".to_string();
                                this.miniapps.fapp_status_notice = Some(msg.clone());
                                this.show_toast(msg, 3_000, cx);
                            }
                            Err(err) => {
                                let msg = format!("发送卡片到对话失败: {err}");
                                this.miniapps.fapp_status_notice = Some(msg.clone());
                                this.show_toast(msg, 4_000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
            if !bot_username.is_empty() && !short_name.is_empty() {
                let req = MiniAppActionRequest::send_data(card_text, None);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .send_mini_app_action_with_token(
                            &fence.token,
                            fence.client_epoch,
                            &bot_username,
                            &short_name,
                            &req,
                        )
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        if !fence.is_valid(this) {
                            return;
                        }
                        match res {
                            Ok(resp) => {
                                if let Some(cid) = resp
                                    .companion_chat_id
                                    .filter(|&id| id > 0)
                                    .map(|id| id as u64)
                                {
                                    if this.stage.read(cx).active_chat_id == Some(cid) {
                                        this.load_historical_messages(cid, cx);
                                    }
                                    this.refresh_chats(cx);
                                }
                                let msg = resp
                                    .toast
                                    .filter(|t| !t.trim().is_empty())
                                    .unwrap_or_else(|| "已发送卡片至对话".to_string());
                                this.miniapps.fapp_status_notice = Some(msg.clone());
                                this.show_toast(msg, 3_000, cx);
                            }
                            Err(err) => {
                                let msg = format!("发送卡片到对话失败: {err}");
                                this.miniapps.fapp_status_notice = Some(msg.clone());
                                this.show_toast(msg, 4_000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
            let msg = "请先登录并打开对话后再发送".to_string();
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 3_500, cx);
            return;
        }

        // `chat.sendData`
        let data = action
            .payload
            .get("data")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .or_else(|| (!v.is_null()).then(|| v.to_string()))
            })
            .filter(|s| !s.is_empty());
        let Some(data_str) = data else {
            let msg = "无法发送：数据内容为空".to_string();
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 3_000, cx);
            return;
        };

        if !bot_username.is_empty() && !short_name.is_empty() {
            let req = MiniAppActionRequest::send_data(
                data_str,
                target_chat_id.map(|id| id as i64),
            );
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let res = fence
                    .client
                    .send_mini_app_action_with_token(
                        &fence.token,
                        fence.client_epoch,
                        &bot_username,
                        &short_name,
                        &req,
                    )
                    .await;
                let _ = weak.update(app, |this, cx| {
                    if !fence.is_valid(this) {
                        return;
                    }
                    match res {
                        Ok(resp) => {
                            if let Some(cid) = resp
                                .companion_chat_id
                                .filter(|&id| id > 0)
                                .map(|id| id as u64)
                            {
                                if this.stage.read(cx).active_chat_id == Some(cid) {
                                    this.load_historical_messages(cid, cx);
                                }
                                this.refresh_chats(cx);
                            }
                            if let Some(scid) = target_chat_id {
                                if this.stage.read(cx).active_chat_id == Some(scid) {
                                    this.load_historical_messages(scid, cx);
                                }
                            }
                            let msg = resp
                                .toast
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or_else(|| "已发送应用数据至对话".to_string());
                            this.miniapps.fapp_status_notice = Some(msg.clone());
                            this.show_toast(msg, 3_000, cx);
                        }
                        Err(err) => {
                            let msg = format!("发送数据到对话失败: {err}");
                            this.miniapps.fapp_status_notice = Some(msg.clone());
                            this.show_toast(msg, 4_000, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        if let Some(cid) = target_chat_id {
            let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
            let msg_req = RichSendMessageRequest {
                chat_id: cid as i64,
                text: Some(data_str.clone()),
                content: Some(MessageContent::plain_text(data_str)),
                client_nonce: Some(fence.client.next_client_nonce()),
                skip_server_bot_reply,
                ..Default::default()
            };
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let res = fence
                    .client
                    .send_message_durable_with_token(&fence.token, fence.client_epoch, msg_req)
                    .await;
                let _ = weak.update(app, |this, cx| {
                    if !fence.is_valid(this) {
                        return;
                    }
                    match res {
                        Ok(_) => {
                            if this.stage.read(cx).active_chat_id == Some(cid) {
                                this.load_historical_messages(cid, cx);
                            }
                            this.refresh_chats(cx);
                            let msg = "已发送应用数据至当前对话".to_string();
                            this.miniapps.fapp_status_notice = Some(msg.clone());
                            this.show_toast(msg, 3_000, cx);
                        }
                        Err(err) => {
                            let msg = format!("发送数据到对话失败: {err}");
                            this.miniapps.fapp_status_notice = Some(msg.clone());
                            this.show_toast(msg, 4_000, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        let msg = "请先登录并打开对话后再发送".to_string();
        self.miniapps.fapp_status_notice = Some(msg.clone());
        self.show_toast(msg, 3_500, cx);
    }

    fn deliver_fapp_rpc_reply_to_miniapps(
        &mut self,
        app_id: &str,
        resp: HostBridgeResponse,
        cx: &mut Context<Self>,
    ) {
        let needle = app_id.trim();
        for ov in self.all_miniapp_entities() {
            let matches = {
                let w = ov.read(cx);
                (!needle.is_empty()
                    && (w.active_fapp_id.as_deref() == Some(needle)
                        || w.app_id.as_deref() == Some(needle)))
                    || needle.is_empty()
            };
            if matches {
                ov.update(cx, |w, wcx| {
                    w.deliver_fapp_rpc_response(resp.clone());
                    wcx.notify();
                });
            }
        }
    }

    fn emit_invoice_closed_to_miniapps(
        &mut self,
        app_id: &str,
        raw_url: Option<&str>,
        order_id: Option<&str>,
        status: &str,
        rail: Option<&str>,
        receipt_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let needle = app_id.trim();
        let mut delivered = false;
        for ov in self.all_miniapp_entities() {
            let matches = {
                let w = ov.read(cx);
                !needle.is_empty()
                    && (w.active_fapp_id.as_deref() == Some(needle)
                        || w.app_id.as_deref() == Some(needle))
            };
            if matches {
                delivered = true;
                ov.update(cx, |w, wcx| {
                    w.emit_invoice_closed(raw_url, order_id, status, rail, receipt_id);
                    wcx.notify();
                });
            }
        }
        if !delivered {
            if let Some(ov) = self.miniapps.miniapp_overlay.clone() {
                ov.update(cx, |w, wcx| {
                    w.emit_invoice_closed(raw_url, order_id, status, rail, receipt_id);
                    wcx.notify();
                });
            }
        }
    }

    fn emit_auth_scope_changed_to_miniapps(
        &mut self,
        app_id: &str,
        granted: &[String],
        revoked: &[String],
        cx: &mut Context<Self>,
    ) {
        let needle = app_id.trim();
        for ov in self.all_miniapp_entities() {
            let matches = {
                let w = ov.read(cx);
                !needle.is_empty()
                    && (w.active_fapp_id.as_deref() == Some(needle)
                        || w.app_id.as_deref() == Some(needle))
            };
            if matches {
                ov.update(cx, |w, wcx| {
                    w.emit_auth_scope_changed(app_id, granted, revoked);
                    wcx.notify();
                });
            }
        }
    }

    fn open_auth_scope_consent_from_action(
        &mut self,
        action: &HostShellAction,
        cx: &mut Context<Self>,
    ) {
        let request_id = action
            .payload
            .get("requestId")
            .and_then(|v| v.as_str())
            .unwrap_or("auth_scope")
            .to_string();
        let app_id = action.app_id.trim().to_string();
        if !self.is_authenticated || self.client.token().is_none() {
            self.deliver_fapp_rpc_reply_to_miniapps(
                &app_id,
                HostBridgeResponse::err(
                    &request_id,
                    RPC_ERR_PERMISSION_DENIED,
                    "PERMISSION_DENIED",
                    "请先登录 Fabushi 账号后再授权应用权限",
                    None,
                ),
                cx,
            );
            self.show_toast("请先登录 Fabushi 账号后再授权应用权限", 3_500, cx);
            cx.notify();
            return;
        }
        let app_name = action
            .payload
            .get("appName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&app_id)
            .to_string();
        let requested_scopes: Vec<String> = action
            .payload
            .get("scopes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let high_risk_scopes: Vec<String> = action
            .payload
            .get("highRiskScopes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let reason = action
            .payload
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let approval_hash = action
            .payload
            .get("approvalHash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let host = self.ensure_fapp_host();
        host.set_pending_auth_scope_consent(Some(PendingAuthScopeConsentModal {
            request_id,
            app_id,
            app_name,
            requested_scopes,
            high_risk_scopes,
            reason,
            approval_hash,
            in_flight: false,
            error_message: None,
        }));
        cx.notify();
    }

    /// Approves the pending Native Auth Scope Consent modal via single-use value-bound
    /// `ApproveOnce`, dispatches the server scope grant, and notifies the MiniApp WebView.
    pub fn approve_pending_auth_scope_consent(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let Some(modal) = host.pending_auth_scope_consent() else {
            return;
        };
        if modal.in_flight {
            return;
        }
        host.update_pending_auth_scope_consent(|m| {
            m.in_flight = true;
            m.error_message = None;
        });
        let _ = host.approve_once_scope(&modal.app_id, &modal.requested_scopes);
        let canonical_req = modal.build_canonical_rpc_request_json();
        let app_id = modal.app_id.clone();
        let auth_gen = self.session_sync.account_generation();
        cx.notify();

        let host_clone = Arc::clone(&host);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let resp = host_clone
                .dispatch_bridge_rpc_bound_async(&app_id, &canonical_req)
                .await;
            let _ = weak.update(app, |this, cx| {
                if !this.session_sync.is_account_generation_current(auth_gen) {
                    return;
                }
                if resp.ok {
                    host_clone.set_pending_auth_scope_consent(None);
                    let granted: Vec<String> = resp
                        .result
                        .as_ref()
                        .and_then(|r| r.get("grantedScopes"))
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    this.deliver_fapp_rpc_reply_to_miniapps(&app_id, resp, cx);
                    this.emit_auth_scope_changed_to_miniapps(&app_id, &granted, &[], cx);
                    this.show_toast("已同意应用权限授权", 2_800, cx);
                } else {
                    let msg = resp
                        .error
                        .as_ref()
                        .map(|e| e.message.clone())
                        .unwrap_or_else(|| "授权请求失败".to_string());
                    host_clone.update_pending_auth_scope_consent(|m| {
                        m.in_flight = false;
                        m.error_message = Some(msg);
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Denies the pending Native Auth Scope Consent modal and returns `SCOPE_DENIED (-32011)`.
    pub fn deny_pending_auth_scope_consent(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let Some(modal) = host.take_pending_auth_scope_consent() else {
            return;
        };
        let err = HostBridgeResponse::err(
            &modal.request_id,
            RPC_ERR_SCOPE_DENIED,
            "SCOPE_DENIED",
            "user denied requested scope authorization",
            None,
        );
        self.deliver_fapp_rpc_reply_to_miniapps(&modal.app_id, err, cx);
        cx.notify();
    }

    fn open_payment_sheet_from_rpc_action(
        &mut self,
        action: &HostShellAction,
        cx: &mut Context<Self>,
    ) {
        let request_id = action
            .payload
            .get("requestId")
            .and_then(|v| v.as_str())
            .unwrap_or("pay_req")
            .to_string();
        let rpc_method = action
            .payload
            .get("rpcMethod")
            .and_then(|v| v.as_str())
            .unwrap_or("payments.requestPayment")
            .to_string();
        let app_id = action.app_id.trim().to_string();
        let app_name = action
            .payload
            .get("appName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&app_id)
            .to_string();
        let pay_token = action
            .payload
            .get("payToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let order_id = action
            .payload
            .get("orderId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let preferred_rail = action
            .payload
            .get("preferredRail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let approval_hash = action
            .payload
            .get("approvalHash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let is_subscription = action
            .payload
            .get("isSubscription")
            .and_then(|v| v.as_bool())
            .unwrap_or(rpc_method == "payments.requestSubscription");

        self.launch_native_payment_sheet(
            NativePaymentOrigin::FabushiHostRpc {
                request_id,
                method: rpc_method,
            },
            app_id,
            app_name,
            pay_token,
            order_id,
            preferred_rail,
            is_subscription,
            approval_hash,
            cx,
        );
    }

    fn open_payment_sheet_from_invoice_action(
        &mut self,
        action: &HostShellAction,
        cx: &mut Context<Self>,
    ) {
        let raw_url = action
            .payload
            .get("rawUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let app_id = action.app_id.trim().to_string();
        let app_name = action
            .payload
            .get("appName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&app_id)
            .to_string();
        let pay_token = action
            .payload
            .get("payToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let order_id = action
            .payload
            .get("orderId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let preferred_rail = action
            .payload
            .get("preferredRail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        self.launch_native_payment_sheet(
            NativePaymentOrigin::TelegramWebAppInvoice { raw_url },
            app_id,
            app_name,
            pay_token,
            order_id,
            preferred_rail,
            false,
            String::new(),
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_native_payment_sheet(
        &mut self,
        origin: NativePaymentOrigin,
        app_id: String,
        app_name: String,
        pay_token: String,
        order_id: String,
        preferred_rail: Option<String>,
        is_subscription: bool,
        approval_hash: String,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.client.token().is_none() {
            match &origin {
                NativePaymentOrigin::FabushiHostRpc { request_id, .. } => {
                    self.deliver_fapp_rpc_reply_to_miniapps(
                        &app_id,
                        HostBridgeResponse::err(
                            request_id,
                            RPC_ERR_PERMISSION_DENIED,
                            "PERMISSION_DENIED",
                            "请先登录 Fabushi 账号后再完成支付",
                            None,
                        ),
                        cx,
                    );
                }
                NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => {
                    self.emit_invoice_closed_to_miniapps(
                        &app_id,
                        Some(raw_url),
                        (!order_id.is_empty()).then_some(order_id.as_str()),
                        "failed",
                        None,
                        None,
                        cx,
                    );
                }
            }
            self.show_toast("请先登录 Fabushi 账号后再支付", 3_500, cx);
            cx.notify();
            return;
        }
        if pay_token.is_empty() || order_id.is_empty() {
            match &origin {
                NativePaymentOrigin::FabushiHostRpc { request_id, .. } => {
                    self.deliver_fapp_rpc_reply_to_miniapps(
                        &app_id,
                        HostBridgeResponse::err(
                            request_id,
                            RPC_ERR_INVALID_PARAMS,
                            "INVALID_PARAMS",
                            "payToken missing valid order_id",
                            None,
                        ),
                        cx,
                    );
                }
                NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => {
                    self.emit_invoice_closed_to_miniapps(
                        &app_id,
                        Some(raw_url),
                        None,
                        "failed",
                        None,
                        None,
                        cx,
                    );
                }
            }
            cx.notify();
            return;
        }

        let host = self.ensure_fapp_host();
        let sheet = PendingNativePaymentSheet::new_loading(
            origin,
            app_id,
            app_name,
            pay_token,
            order_id.clone(),
            preferred_rail,
            is_subscription,
            approval_hash,
        );
        host.set_pending_native_payment_sheet(Some(sheet));
        cx.notify();

        let client = Arc::clone(&self.client);
        let auth_gen = self.session_sync.account_generation();
        let host_clone = Arc::clone(&host);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .get_miniapp_payment_order(&order_id, Some(MiniAppPlatform::Desktop))
                .await;
            let _ = weak.update(app, |this, cx| {
                if !this.session_sync.is_account_generation_current(auth_gen) {
                    return;
                }
                host_clone.update_pending_native_payment_sheet(|s| {
                    if s.order_id != order_id {
                        return;
                    }
                    match res {
                        Ok(detail) => {
                            let _ = s.apply_authoritative_order(detail);
                        }
                        Err(err) => {
                            s.loading_order = false;
                            s.error_message = Some(format!("无法从服务端核验权威订单: {err}"));
                        }
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Updates the selected payment rail inside the open Native Payment Sheet.
    pub fn select_native_payment_sheet_rail(
        &mut self,
        rail: MiniAppPaymentRail,
        cx: &mut Context<Self>,
    ) {
        let host = self.ensure_fapp_host();
        host.update_pending_native_payment_sheet(|s| {
            let _ = s.select_rail(rail);
        });
        cx.notify();
    }

    /// Opens a validated public fiat checkout URL in the user's system browser.
    pub fn open_native_payment_checkout_url(&mut self, url: String, cx: &mut Context<Self>) {
        if browser_policy::is_public_http_url(&url) {
            self.open_external_url_with_toast(&url, cx);
        } else {
            self.show_toast("已拦截非公网或非法支付跳转链接", 3_500, cx);
        }
        cx.notify();
    }

    /// Confirms payment in the Native Payment Sheet, granting single-use value-bound `ApproveOnce`
    /// bound strictly to `{ payToken, preferredRail }` and refreshing wallet balance on Stars pay.
    pub fn confirm_native_payment_sheet(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let Some(sheet) = host.pending_native_payment_sheet() else {
            return;
        };
        if !sheet.can_confirm() {
            return;
        }
        let Some(selected_rail) = sheet.selected_rail else {
            return;
        };
        host.update_pending_native_payment_sheet(|s| {
            s.submitting_payment = true;
            s.error_message = None;
        });
        cx.notify();

        let auth_gen = self.session_sync.account_generation();
        let app_id = sheet.app_id.clone();
        let order_id = sheet.order_id.clone();
        let pay_token = sheet.pay_token.clone();
        let host_clone = Arc::clone(&host);
        let origin = sheet.origin.clone();

        match origin.clone() {
            NativePaymentOrigin::FabushiHostRpc { method, .. } => {
                let Some(canonical_req) = sheet.build_canonical_rpc_request_json() else {
                    host.update_pending_native_payment_sheet(|s| {
                        s.submitting_payment = false;
                    });
                    return;
                };
                let _ = host.approve_once_payment(
                    &app_id,
                    &method,
                    &pay_token,
                    Some(selected_rail.as_str()),
                );
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let resp = host_clone
                        .dispatch_bridge_rpc_bound_async(&app_id, &canonical_req)
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        if !this.session_sync.is_account_generation_current(auth_gen) {
                            return;
                        }
                        if resp.ok {
                            let status = resp
                                .result
                                .as_ref()
                                .and_then(|r| r.get("status"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("pending_pay");
                            let receipt_id = resp
                                .result
                                .as_ref()
                                .and_then(|r| r.get("receiptId"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            if status == "paid" {
                                host_clone.set_pending_native_payment_sheet(None);
                                if selected_rail == MiniAppPaymentRail::Stars {
                                    this.refresh_wallet(cx);
                                }
                                this.deliver_fapp_rpc_reply_to_miniapps(&app_id, resp, cx);
                                this.emit_invoice_closed_to_miniapps(
                                    &app_id,
                                    None,
                                    Some(&order_id),
                                    "paid",
                                    Some(selected_rail.as_str()),
                                    receipt_id.as_deref(),
                                    cx,
                                );
                                this.show_toast("支付成功", 3_000, cx);
                            } else if let Some(val) = resp.result.clone() {
                                if let Ok(pay_dto) =
                                    serde_json::from_value::<
                                        gpui_telegram_proto::miniapp_auth_payments_contracts::PayMiniAppOrderResponse,
                                    >(val)
                                {
                                    let has_fiat_handoff = pay_dto.checkout_url.is_some()
                                        || pay_dto.qr_code_url.is_some();
                                    host_clone.update_pending_native_payment_sheet(|s| {
                                        if s.order_id == order_id {
                                            s.apply_pay_response(pay_dto);
                                        }
                                    });
                                    if has_fiat_handoff {
                                        this.start_native_payment_sheet_auto_poll(
                                            Arc::clone(&host_clone),
                                            order_id.clone(),
                                            app_id.clone(),
                                            origin.clone(),
                                            Some(selected_rail),
                                            auth_gen,
                                            cx,
                                        );
                                    }
                                } else {
                                    host_clone.update_pending_native_payment_sheet(|s| {
                                        s.submitting_payment = false;
                                    });
                                }
                            } else {
                                host_clone.update_pending_native_payment_sheet(|s| {
                                    s.submitting_payment = false;
                                });
                            }
                        } else {
                            let msg = resp
                                .error
                                .as_ref()
                                .map(|e| e.message.clone())
                                .unwrap_or_else(|| "支付请求失败".to_string());
                            host_clone.update_pending_native_payment_sheet(|s| {
                                if s.order_id == order_id {
                                    s.submitting_payment = false;
                                    s.error_message = Some(msg);
                                }
                            });
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => {
                // Explicit user confirmation already occurred in the Native Payment Sheet.
                // This path calls `client.pay_miniapp_order` directly without entering
                // `HostBridgeDispatcher`, so we MUST NOT mint an unconsumed `ApproveOnce`
                // grant in `host.dispatcher().approvals()` (prevents dangling grant leaks).
                let client = Arc::clone(&self.client);
                let req = PayMiniAppOrderRequest {
                    pay_token,
                    rail: selected_rail,
                    platform: MiniAppPlatform::Desktop,
                    idempotency_key: Some(format!(
                        "desktop-invoice:{order_id}:{}",
                        selected_rail.as_str()
                    )),
                    return_url: None,
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = client.pay_miniapp_order(&order_id, &req).await;
                    let _ = weak.update(app, |this, cx| {
                        if !this.session_sync.is_account_generation_current(auth_gen) {
                            return;
                        }
                        match res {
                            Ok(paid) => {
                                if paid.status == MiniAppOrderStatus::Paid {
                                    host_clone.set_pending_native_payment_sheet(None);
                                    if paid.rail == MiniAppPaymentRail::Stars {
                                        this.refresh_wallet(cx);
                                    }
                                    this.emit_invoice_closed_to_miniapps(
                                        &app_id,
                                        Some(&raw_url),
                                        Some(&paid.order_id),
                                        "paid",
                                        Some(paid.rail.as_str()),
                                        paid.receipt_id.as_deref(),
                                        cx,
                                    );
                                    this.show_toast("支付成功", 3_000, cx);
                                } else {
                                    let has_fiat_handoff = paid.checkout_url.is_some()
                                        || paid.qr_code_url.is_some();
                                    host_clone.update_pending_native_payment_sheet(|s| {
                                        if s.order_id == order_id {
                                            s.apply_pay_response(paid);
                                        }
                                    });
                                    if has_fiat_handoff {
                                        this.start_native_payment_sheet_auto_poll(
                                            Arc::clone(&host_clone),
                                            order_id.clone(),
                                            app_id.clone(),
                                            origin.clone(),
                                            Some(selected_rail),
                                            auth_gen,
                                            cx,
                                        );
                                    }
                                }
                            }
                            Err(err) => {
                                host_clone.update_pending_native_payment_sheet(|s| {
                                    if s.order_id == order_id {
                                        s.submitting_payment = false;
                                        s.error_message = Some(format!("支付失败: {err}"));
                                    }
                                });
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// Applies an authoritative polled [`MiniAppOrderDetailResponse`] to the open Native Payment Sheet.
    ///
    /// Returns `true` when the polling lifecycle should stop (sheet closed/replaced or order settled/terminal).
    #[allow(clippy::too_many_arguments)]
    fn apply_polled_payment_order_detail(
        &mut self,
        host: &Arc<DesktopFappHost>,
        order_id: &str,
        app_id: &str,
        origin: &NativePaymentOrigin,
        selected_rail: Option<MiniAppPaymentRail>,
        detail: MiniAppOrderDetailResponse,
        notify_pending: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let still_open_same_order = host
            .pending_native_payment_sheet()
            .is_some_and(|s| s.order_id == order_id);
        if !still_open_same_order {
            return true;
        }
        if detail.status == MiniAppOrderStatus::Paid {
            host.set_pending_native_payment_sheet(None);
            let rail = detail.selected_rail.or(selected_rail);
            if rail == Some(MiniAppPaymentRail::Stars) {
                self.refresh_wallet(cx);
            }
            let paid_dto = gpui_telegram_proto::miniapp_auth_payments_contracts::PayMiniAppOrderResponse {
                order_id: detail.order_id.clone(),
                status: detail.status,
                rail: rail.unwrap_or(MiniAppPaymentRail::Stripe),
                currency: detail.currency.clone(),
                amount_minor: detail.amount_minor,
                paid_at_ms: detail.paid_at_ms,
                receipt_id: detail.receipt_id.clone(),
                checkout_url: None,
                qr_code_url: None,
                client_secret: None,
                order_string: None,
                buyer_stars_balance_after: detail.buyer_stars_balance,
            };
            if let NativePaymentOrigin::FabushiHostRpc { request_id, .. } = origin {
                self.deliver_fapp_rpc_reply_to_miniapps(
                    app_id,
                    HostBridgeResponse::ok(request_id, pay_response_to_bridge_json(&paid_dto)),
                    cx,
                );
            }
            let raw_url = match origin {
                NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => Some(raw_url.as_str()),
                NativePaymentOrigin::FabushiHostRpc { .. } => None,
            };
            self.emit_invoice_closed_to_miniapps(
                app_id,
                raw_url,
                Some(&detail.order_id),
                "paid",
                rail.map(|r| r.as_str()),
                detail.receipt_id.as_deref(),
                cx,
            );
            self.show_toast("支付已确认完成", 3_000, cx);
            true
        } else if detail.status.is_terminal() {
            host.set_pending_native_payment_sheet(None);
            let closed_status = if detail.status == MiniAppOrderStatus::Closed {
                "cancelled"
            } else {
                "failed"
            };
            if let NativePaymentOrigin::FabushiHostRpc { request_id, .. } = origin {
                self.deliver_fapp_rpc_reply_to_miniapps(
                    app_id,
                    HostBridgeResponse::err(
                        request_id,
                        RPC_ERR_PAYMENT_FAILED,
                        "PAYMENT_FAILED",
                        format!("order ended in status `{}`", detail.status.as_str()),
                        None,
                    ),
                    cx,
                );
            }
            let raw_url = match origin {
                NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => Some(raw_url.as_str()),
                NativePaymentOrigin::FabushiHostRpc { .. } => None,
            };
            self.emit_invoice_closed_to_miniapps(
                app_id,
                raw_url,
                Some(&detail.order_id),
                closed_status,
                None,
                None,
                cx,
            );
            true
        } else {
            host.update_pending_native_payment_sheet(|s| {
                if s.order_id == order_id {
                    s.authoritative_order = Some(detail);
                    s.error_message = None;
                }
            });
            if notify_pending {
                self.show_toast("订单等待支付渠道确认中...", 2_500, cx);
            }
            false
        }
    }

    /// Spawns a bounded background poller (every 3s, up to 10 minutes / order expiry) that
    /// automatically settles the deferred payment RPC once the PSP webhook marks the order paid.
    #[allow(clippy::too_many_arguments)]
    fn start_native_payment_sheet_auto_poll(
        &mut self,
        host: Arc<DesktopFappHost>,
        order_id: String,
        app_id: String,
        origin: NativePaymentOrigin,
        selected_rail: Option<MiniAppPaymentRail>,
        auth_gen: u64,
        cx: &mut Context<Self>,
    ) {
        const POLL_INTERVAL: Duration = Duration::from_secs(3);
        const MAX_POLL_ITERATIONS: usize = 200; // 200 * 3s = 10 minutes hard upper bound

        let client = Arc::clone(&self.client);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut consecutive_errors: u32 = 0;
            for _ in 0..MAX_POLL_ITERATIONS {
                app.background_executor().timer(POLL_INTERVAL).await;
                let keep_polling = weak
                    .update(app, |this, _| {
                        if !this.session_sync.is_account_generation_current(auth_gen) {
                            return false;
                        }
                        let Some(sheet) = host.pending_native_payment_sheet() else {
                            return false;
                        };
                        if sheet.order_id != order_id
                            || (sheet.fiat_checkout_url.is_none()
                                && sheet.fiat_qr_code_url.is_none())
                        {
                            return false;
                        }
                        if let Some(ref auth_order) = sheet.authoritative_order {
                            if auth_order.expires_at_ms > 0
                                && chrono::Utc::now().timestamp_millis()
                                    > auth_order.expires_at_ms.saturating_add(5_000)
                            {
                                return false;
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }

                let res = client
                    .get_miniapp_payment_order(&order_id, Some(MiniAppPlatform::Desktop))
                    .await;

                let done = weak
                    .update(app, |this, cx| {
                        if !this.session_sync.is_account_generation_current(auth_gen) {
                            return true;
                        }
                        match res {
                            Ok(detail) => {
                                consecutive_errors = 0;
                                let finished = this.apply_polled_payment_order_detail(
                                    &host,
                                    &order_id,
                                    &app_id,
                                    &origin,
                                    selected_rail,
                                    detail,
                                    false,
                                    cx,
                                );
                                cx.notify();
                                finished
                            }
                            Err(err) => {
                                consecutive_errors = consecutive_errors.saturating_add(1);
                                if consecutive_errors >= 3 {
                                    host.update_pending_native_payment_sheet(|s| {
                                        if s.order_id == order_id {
                                            s.error_message = Some(format!(
                                                "自动刷新订单状态暂不可用，可点击手动刷新: {err}"
                                            ));
                                        }
                                    });
                                    cx.notify();
                                }
                                false
                            }
                        }
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    /// Refreshes the authoritative status of a pending fiat checkout order in the Native Payment Sheet.
    pub fn refresh_native_payment_sheet_status(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let Some(sheet) = host.pending_native_payment_sheet() else {
            return;
        };
        let order_id = sheet.order_id.clone();
        let app_id = sheet.app_id.clone();
        let origin = sheet.origin.clone();
        let selected_rail = sheet.selected_rail;
        let client = Arc::clone(&self.client);
        let auth_gen = self.session_sync.account_generation();
        let host_clone = Arc::clone(&host);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .get_miniapp_payment_order(&order_id, Some(MiniAppPlatform::Desktop))
                .await;
            let _ = weak.update(app, |this, cx| {
                if !this.session_sync.is_account_generation_current(auth_gen) {
                    return;
                }
                match res {
                    Ok(detail) => {
                        let _ = this.apply_polled_payment_order_detail(
                            &host_clone,
                            &order_id,
                            &app_id,
                            &origin,
                            selected_rail,
                            detail,
                            true,
                            cx,
                        );
                    }
                    Err(err) => {
                        host_clone.update_pending_native_payment_sheet(|s| {
                            if s.order_id == order_id {
                                s.error_message = Some(format!("查询订单状态失败: {err}"));
                            }
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Cancels the pending Native Payment Sheet, optionally notifies the server to cancel the
    /// unpaid order, and delivers `PAYMENT_CANCELLED (-32012)` + `invoice_closed("cancelled")`.
    pub fn cancel_native_payment_sheet(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let Some(sheet) = host.take_pending_native_payment_sheet() else {
            return;
        };
        let should_cancel_remote = self.is_authenticated
            && self.client.token().is_some()
            && !sheet.order_id.is_empty()
            && sheet.authoritative_order.as_ref().is_none_or(|o| {
                !o.status.is_terminal() && o.status != MiniAppOrderStatus::Paid
            });
        if should_cancel_remote {
            let client = Arc::clone(&self.client);
            let order_id = sheet.order_id.clone();
            cx.spawn(async move |_: WeakEntity<Self>, _: &mut AsyncApp| {
                let _ = client
                    .cancel_miniapp_order(
                        &order_id,
                        &CancelMiniAppOrderRequest {
                            reason: Some("user_cancelled".to_string()),
                        },
                    )
                    .await;
            })
            .detach();
        }
        if let NativePaymentOrigin::FabushiHostRpc { ref request_id, .. } = sheet.origin {
            self.deliver_fapp_rpc_reply_to_miniapps(
                &sheet.app_id,
                HostBridgeResponse::err(
                    request_id,
                    RPC_ERR_PAYMENT_CANCELLED,
                    "PAYMENT_CANCELLED",
                    "payment cancelled by user",
                    None,
                ),
                cx,
            );
        }
        self.emit_invoice_closed_to_miniapps(
            &sheet.app_id,
            sheet.raw_invoice_url(),
            (!sheet.order_id.is_empty()).then_some(sheet.order_id.as_str()),
            "cancelled",
            sheet.selected_rail.map(|r| r.as_str()),
            None,
            cx,
        );
        cx.notify();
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

    /// Synchronizes all installed standard `.zip`/`.tar.gz`/`.fapp` plugins' declared automations
    /// into Layer-1 [`fabushi_harness::FabushiWorkflowService`] + `FabushiScheduler`, disabling
    /// automations for quarantined/disabled plugins and removing those for uninstalled plugins.
    pub fn sync_installed_plugin_automations_with_scheduler(
        &mut self,
        host: &Arc<DesktopFappHost>,
        cx: &mut Context<Self>,
    ) {
        use fabushi_harness::apps::automation_lifecycle::{
            PluginAutomationSyncOptions, remove_plugin_automations, set_plugin_automations_enabled,
            sync_installed_plugin_automations,
        };

        let harness = self.ensure_fabushi_harness();
        if !harness.has_wasm_backend() {
            harness.attach_plugin_dispatcher(Arc::clone(host.dispatcher()));
        }
        let wf_service = harness.workflow_service();
        let owner_user_id = self.session_sync.user_id.map(|id| id.to_string());
        let owner_bot_id = self.active_chat_bot_id(cx).map(|id| id.to_string());
        let target_chat_id = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        )
        .map(|cid| cid as i64);
        let sync_opts = PluginAutomationSyncOptions {
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            default_deliver_to_chat: None,
        };

        let installed = host.list_installed();
        let mut installed_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut any_changed = false;
        let mut any_registered = false;

        for rec in &installed {
            installed_ids.insert(rec.app_id.clone());
            if rec.status == InstalledAppStatus::Active {
                match sync_installed_plugin_automations(
                    host.installer(),
                    &wf_service,
                    &rec.app_id,
                    &sync_opts,
                ) {
                    Ok(report) => {
                        if !report.registered_workflow_ids.is_empty()
                            || !report.updated_workflow_ids.is_empty()
                        {
                            any_registered = true;
                            any_changed = true;
                        }
                        if !report.disabled_workflow_ids.is_empty()
                            || !report.removed_workflow_ids.is_empty()
                        {
                            any_changed = true;
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[FabushiDesktop][WARN][shell_fapp_host] plugin automation sync skipped app_id={} err={err}",
                            rec.app_id
                        );
                    }
                }
            } else if let Ok(disabled) =
                set_plugin_automations_enabled(&wf_service, &rec.app_id, false)
            {
                if !disabled.is_empty() {
                    any_changed = true;
                }
            }
        }

        // Remove workflows belonging to plugins that were uninstalled since the last sync.
        if let Ok(all_wfs) = wf_service.list_workflows(None, None, false) {
            let mut stale_plugin_ids: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            for wf in all_wfs {
                if let Some(plugin_id) = wf.source_plugin_app_id {
                    if !installed_ids.contains(&plugin_id) {
                        stale_plugin_ids.insert(plugin_id);
                    }
                }
            }
            for stale_id in stale_plugin_ids {
                if let Ok(removed) = remove_plugin_automations(&wf_service, &stale_id) {
                    if !removed.is_empty() {
                        any_changed = true;
                    }
                }
            }
        }

        let picker_items = Self::build_installed_plugin_picker_items(&installed, &wf_service);
        if let Some(ws) = self.openbot_workspace.clone() {
            ws.update(cx, |w, wcx| {
                w.sync_installed_plugins(picker_items);
                if any_changed {
                    w.hydrate_workflows_live();
                }
                wcx.notify();
            });
        }

        if any_registered {
            self.ensure_workflow_event_sink_and_scheduler(cx);
        }
        if any_changed {
            self.sync_local_workflows_to_tasks_workspace(cx);
        }
    }

    /// Collects live [`crate::views::openbot::workflow_canvas::InstalledPluginPickerItem`] metadata
    /// for all active installed `.zip` / `.tar.gz` plugins so Workflow Canvas (`Run (plugin_app)` &
    /// `Agent` plugin binding) and Automations Studio stay synced with disk state.
    pub fn build_installed_plugin_picker_items(
        installed: &[InstalledAppRecord],
        wf_service: &fabushi_harness::FabushiWorkflowService,
    ) -> Vec<crate::views::openbot::workflow_canvas::InstalledPluginPickerItem> {
        let mut items: Vec<_> = installed
            .iter()
            .filter(|rec| rec.status == InstalledAppStatus::Active)
            .map(|rec| {
                let has_ui = rec.manifest.entry.web_index.is_some()
                    || rec.manifest.entry.ui_schema.is_some();
                let bound_workflows = wf_service
                    .list_workflows_by_plugin(&rec.app_id)
                    .unwrap_or_default();
                let mut automation_ids: Vec<String> = bound_workflows
                    .iter()
                    .filter_map(|wf| wf.source_plugin_automation_id.clone())
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                automation_ids.sort();
                automation_ids.dedup();
                let has_zero_token_automations = !automation_ids.is_empty()
                    || rec.manifest.entry.logic_wasm.is_some();
                let description = {
                    let desc = rec.manifest.description.trim();
                    if !desc.is_empty() {
                        desc.to_string()
                    } else {
                        rec.manifest
                            .listing
                            .as_ref()
                            .and_then(|l| l.tagline.as_deref())
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string()
                    }
                };
                let version = if !rec.version.trim().is_empty() {
                    rec.version.trim().to_string()
                } else {
                    rec.manifest.version.trim().to_string()
                };
                let category = rec.manifest.category.trim().to_string();
                let companion_bot_id = rec
                    .manifest
                    .author
                    .creator_bot_user_id
                    .filter(|&id| id > 0)
                    .map(|id| id.to_string())
                    .or_else(|| {
                        bound_workflows.iter().find_map(|wf| {
                            wf.owner_bot_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string)
                        })
                    });
                let companion_bot_username = rec
                    .manifest
                    .compat
                    .as_ref()
                    .and_then(|c| c.bot_username.as_deref())
                    .map(|s| s.trim().trim_start_matches('@'))
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                crate::views::openbot::workflow_canvas::InstalledPluginPickerItem {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    name: if rec.name.trim().is_empty() {
                        rec.app_id.clone()
                    } else {
                        rec.name.clone()
                    },
                    has_ui,
                    has_zero_token_automations,
                    automation_ids,
                    description,
                    version,
                    category,
                    companion_bot_id,
                    companion_bot_username,
                }
            })
            .collect();
        items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        items
    }

    /// Returns current [`crate::views::openbot::workflow_canvas::InstalledPluginPickerItem`] entries
    /// from the live desktop plugin host & workflow service.
    pub fn installed_plugin_picker_items(
        &mut self,
    ) -> Vec<crate::views::openbot::workflow_canvas::InstalledPluginPickerItem> {
        let host = self.ensure_fapp_host();
        let wf_service = self.ensure_fabushi_harness().workflow_service();
        let installed = host.list_installed();
        Self::build_installed_plugin_picker_items(&installed, &wf_service)
    }

    /// Executes an installed plugin's `workflow.trigger` host-bridge call directly against
    /// Layer-1 [`fabushi_harness::FabushiWorkflowService`] (enforcing plugin ownership isolation).
    pub fn dispatch_fapp_workflow_trigger(
        &mut self,
        action: &HostShellAction,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let requested_wf = action
            .payload
            .get("workflowId")
            .or_else(|| action.payload.get("automationId"))
            .or_else(|| action.payload.get("id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        if requested_wf.is_empty() {
            let msg = if is_zh {
                format!("插件 {} 的 workflow.trigger 缺少 workflowId", action.app_id)
            } else {
                format!("Plugin {} workflow.trigger missing workflowId", action.app_id)
            };
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 3_000, cx);
            return;
        }

        let host = self.ensure_fapp_host();
        self.sync_installed_plugin_automations_with_scheduler(&host, cx);
        let svc = self.ensure_fabushi_harness().workflow_service();
        let Some(resolved_id) =
            resolve_plugin_triggered_workflow_id(&svc, &action.app_id, requested_wf)
        else {
            let msg = if is_zh {
                format!(
                    "未找到插件 {} 注册的自动化工作流「{}」",
                    action.app_id, requested_wf
                )
            } else {
                format!(
                    "No registered automation '{}' found for plugin {}",
                    requested_wf, action.app_id
                )
            };
            self.miniapps.fapp_status_notice = Some(msg.clone());
            self.show_toast(msg, 3_500, cx);
            return;
        };

        let dry_run = action
            .payload
            .get("dryRun")
            .or_else(|| action.payload.get("dry_run"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let inputs = action
            .payload
            .get("inputs")
            .or_else(|| action.payload.get("params"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let rt_handle = self.client.runtime().handle().clone();
        let app_id = action.app_id.clone();
        let req_wf_owned = requested_wf.to_string();

        self.ensure_workflow_event_sink_and_scheduler(cx);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let wf_id_bg = resolved_id.clone();
            let join_res = rt_handle
                .spawn(async move {
                    svc.run_workflow_now(&wf_id_bg, dry_run, inputs)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match join_res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Task join error: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let is_zh = shell.active_lang_id().starts_with("zh");
                shell.sync_local_workflows_to_tasks_workspace(cx);
                match outcome {
                    Ok(report) => {
                        let status_msg = match report.status {
                            fabushi_harness::WorkflowRunStatus::Skipped => {
                                if is_zh {
                                    format!("自动化 {app_id}::{req_wf_owned} 无变化跳过 (0 Token)")
                                } else {
                                    format!("Automation {app_id}::{req_wf_owned} skipped (no changes)")
                                }
                            }
                            fabushi_harness::WorkflowRunStatus::PausedForTakeover
                            | fabushi_harness::WorkflowRunStatus::PausedForApproval => {
                                if is_zh {
                                    format!(
                                        "自动化 {app_id}::{req_wf_owned} 需要人工接管，请在「自动化」中恢复"
                                    )
                                } else {
                                    format!(
                                        "Automation {app_id}::{req_wf_owned} requires human takeover — resume in Automations"
                                    )
                                }
                            }
                            fabushi_harness::WorkflowRunStatus::Completed => {
                                let summary = fabushi_harness::workflows::summarize_workflow_report(&report);
                                if is_zh {
                                    format!(
                                        "已完成 {app_id}::{req_wf_owned} ({} Token · {}ms): {summary}",
                                        report.llm_tokens_used, report.duration_ms
                                    )
                                } else {
                                    format!(
                                        "Completed {app_id}::{req_wf_owned} ({} tokens · {}ms): {summary}",
                                        report.llm_tokens_used, report.duration_ms
                                    )
                                }
                            }
                            _ => {
                                let err = report
                                    .error
                                    .unwrap_or_else(|| report.status.as_str().to_string());
                                if is_zh {
                                    format!("自动化 {app_id}::{req_wf_owned} 执行失败: {err}")
                                } else {
                                    format!("Automation {app_id}::{req_wf_owned} failed: {err}")
                                }
                            }
                        };
                        shell.miniapps.fapp_status_notice = Some(status_msg.clone());
                        shell.show_non_chat_toast(status_msg, 3_200, cx);
                    }
                    Err(err) => {
                        let msg = if is_zh {
                            format!("触发插件工作流失败 ({app_id}::{req_wf_owned}): {err}")
                        } else {
                            format!("Plugin workflow trigger failed ({app_id}::{req_wf_owned}): {err}")
                        };
                        shell.miniapps.fapp_status_notice = Some(msg.clone());
                        shell.show_non_chat_toast(msg, 3_600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Packages an existing Fabushi automation into a verified standard `.zip` plugin package
    /// (`manifest.json` + `SKILL.md` + `automations.json` + `scripts/*`) and installs it locally.
    pub fn package_and_install_automation_plugin(
        &mut self,
        workflow_id: String,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let svc = self.ensure_fabushi_harness().workflow_service();
        let record = match svc.get_workflow(&workflow_id) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                let msg = if is_zh {
                    format!("未找到自动化「{workflow_id}」")
                } else {
                    format!("Automation `{workflow_id}` not found")
                };
                self.show_non_chat_toast(msg, 3_000, cx);
                return;
            }
            Err(err) => {
                self.show_non_chat_toast(format!("读取自动化失败: {err}"), 3_200, cx);
                return;
            }
        };

        let skill_md = format!(
            "# {}\n\n{}\n\n- Workflow ID: `{}`\n- Execution Mode: `{}`\n",
            record.name,
            if record.description.trim().is_empty() {
                "Fabushi standardized zero-token automation plugin."
            } else {
                record.description.as_str()
            },
            record.workflow_id,
            record.mode.as_str()
        );
        let (companion_bot_user_id, companion_bot_username) =
            self.resolve_companion_bot_identity_for_owner(record.owner_bot_id.as_deref());
        let packaged = match fabushi_harness::apps::automation_packager::package_workflow_record_as_plugin_with_options(
            &record,
            fabushi_harness::apps::automation_packager::PackageWorkflowPluginOptions {
                skill_markdown: Some(skill_md),
                ui_web_files: std::collections::BTreeMap::new(),
                ui_schema: None,
                companion_bot_user_id,
                companion_bot_username,
                auto_generate_miniapp_ui: true,
            },
            None,
        ) {
            Ok(pkg) => pkg,
            Err(err) => {
                let msg = if is_zh {
                    format!("打包 0-Token 插件失败: {err}")
                } else {
                    format!("Failed to package 0-Token plugin: {err}")
                };
                self.show_non_chat_toast(msg, 3_600, cx);
                return;
            }
        };

        let file_name = format!("{}.zip", packaged.manifest.slug);
        let host = self.ensure_fapp_host();
        match host.install_standard_plugin_archive_with_gate(
            &packaged.zip_bytes,
            Some(&file_name),
            false,
        ) {
            Ok(
                crate::components::bots::fapp_host::DesktopStandardPluginInstallResult::Installed {
                    outcome,
                    ..
                },
            ) => {
                self.sync_fapp_contributions(cx);
                let picker_items = self.installed_plugin_picker_items();
                if let Some(ws) = self.openbot_workspace.clone() {
                    ws.update(cx, |w, wcx| {
                        w.sync_installed_plugins(picker_items);
                        w.hydrate_workflows_live();
                        wcx.notify();
                    });
                }
                let msg = if is_zh {
                    format!(
                        "已沉淀并安装标准插件「{}」({file_name} · SHA256 {}…)",
                        outcome.record.name,
                        &packaged.package_sha256[..12.min(packaged.package_sha256.len())]
                    )
                } else {
                    format!(
                        "Packaged & installed standard plugin \"{}\" ({file_name})",
                        outcome.record.name
                    )
                };
                self.show_non_chat_toast(msg, 3_600, cx);
            }
            Ok(
                crate::components::bots::fapp_host::DesktopStandardPluginInstallResult::PendingPermissionDiff(
                    gate,
                ),
            ) => {
                self.miniapps.pending_fapp_permission_diff = Some(gate);
                self.show_non_chat_toast(
                    if is_zh {
                        "插件升级请求新增权限，请确认后完成安装"
                    } else {
                        "Plugin upgrade requests new permissions — please confirm"
                    },
                    3_400,
                    cx,
                );
            }
            Err(err) => {
                let msg = if is_zh {
                    format!("本地安装打包插件失败: {err}")
                } else {
                    format!("Local install of packaged plugin failed: {err}")
                };
                self.show_non_chat_toast(msg, 3_600, cx);
            }
        }
        cx.notify();
    }

    /// Exports an existing Fabushi automation as a deterministic standard `.zip` plugin archive
    /// to a user-chosen folder via the native OS directory picker.
    pub fn export_automation_plugin_zip(
        &mut self,
        workflow_id: String,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let svc = self.ensure_fabushi_harness().workflow_service();
        let record = match svc.get_workflow(&workflow_id) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                self.show_non_chat_toast(
                    if is_zh {
                        format!("未找到自动化「{workflow_id}」")
                    } else {
                        format!("Automation `{workflow_id}` not found")
                    },
                    3_000,
                    cx,
                );
                return;
            }
            Err(err) => {
                self.show_non_chat_toast(format!("读取自动化失败: {err}"), 3_200, cx);
                return;
            }
        };

        let skill_md = format!(
            "# {}\n\n{}\n",
            record.name,
            if record.description.trim().is_empty() {
                "Fabushi standardized automation plugin."
            } else {
                record.description.as_str()
            }
        );
        let (companion_bot_user_id, companion_bot_username) =
            self.resolve_companion_bot_identity_for_owner(record.owner_bot_id.as_deref());
        let packaged = match fabushi_harness::apps::automation_packager::package_workflow_record_as_plugin_with_options(
            &record,
            fabushi_harness::apps::automation_packager::PackageWorkflowPluginOptions {
                skill_markdown: Some(skill_md),
                ui_web_files: std::collections::BTreeMap::new(),
                ui_schema: None,
                companion_bot_user_id,
                companion_bot_username,
                auto_generate_miniapp_ui: true,
            },
            None,
        ) {
            Ok(pkg) => pkg,
            Err(err) => {
                self.show_non_chat_toast(format!("导出 .zip 插件失败: {err}"), 3_600, cx);
                return;
            }
        };

        let file_name = format!("{}.zip", packaged.manifest.slug);
        let zip_bytes = packaged.zip_bytes;
        let prompt_title = if is_zh {
            format!("选择导出目录（将保存为 {file_name}）")
        } else {
            format!("Choose export folder (will save as {file_name})")
        };
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(gpui::SharedString::from(prompt_title)),
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(dir) = paths.into_iter().next() {
                    let target = dir.join(&file_name);
                    let write_res = std::fs::write(&target, &zip_bytes);
                    let _ = weak.update(app, |shell, cx| {
                        let is_zh = shell.active_lang_id().starts_with("zh");
                        match write_res {
                            Ok(()) => {
                                let msg = if is_zh {
                                    format!("已导出标准自动化插件: {}", target.display())
                                } else {
                                    format!("Exported standard automation plugin: {}", target.display())
                                };
                                shell.show_non_chat_toast(msg, 3_600, cx);
                            }
                            Err(err) => {
                                shell.show_non_chat_toast(
                                    format!("写入 .zip 失败: {err}"),
                                    3_600,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

/// Converts a store [`AppCatalogItemDto`] with `distribution_kind == HostedUrl` into a validated
/// Layer-1 [`FabushiAppManifestV1`] via 1:1 serde wire roundtrip.
pub fn catalog_item_to_hosted_manifest(
    item: &AppCatalogItemDto,
) -> Result<FabushiAppManifestV1, String> {
    if item.distribution_kind != ProtoDistributionKind::HostedUrl {
        return Err(format!(
            "catalog item `{}` is not a hostedUrl app",
            item.id
        ));
    }
    if let Some(ref wire_manifest) = item.manifest {
        let val = serde_json::to_value(wire_manifest)
            .map_err(|e| format!("serialize wire manifest: {e}"))?;
        let mut manifest: FabushiAppManifestV1 = serde_json::from_value(val)
            .map_err(|e| format!("convert wire manifest to harness manifest: {e}"))?;
        manifest.distribution_kind = HarnessDistributionKind::HostedUrl;
        if manifest.hosted_web.is_none() {
            if let Some(ref hw) = item.hosted_web {
                let hw_val =
                    serde_json::to_value(hw).map_err(|e| format!("serialize hostedWeb: {e}"))?;
                manifest.hosted_web = Some(
                    serde_json::from_value::<HarnessHostedWebAppSpec>(hw_val)
                        .map_err(|e| format!("convert hostedWeb: {e}"))?,
                );
            }
        }
        return Ok(manifest);
    }

    let wire_hw = item
        .hosted_web
        .as_ref()
        .ok_or_else(|| format!("catalog item `{}` missing hostedWeb metadata", item.id))?;
    let hw_val =
        serde_json::to_value(wire_hw).map_err(|e| format!("serialize hostedWeb: {e}"))?;
    let hosted_web: HarnessHostedWebAppSpec =
        serde_json::from_value(hw_val).map_err(|e| format!("convert hostedWeb: {e}"))?;
    let listing = match item.listing.as_ref() {
        Some(l) => {
            let lv = serde_json::to_value(l).map_err(|e| format!("serialize listing: {e}"))?;
            Some(
                serde_json::from_value::<HarnessListingSpec>(lv)
                    .map_err(|e| format!("convert listing: {e}"))?,
            )
        }
        None => None,
    };
    let trust_val = serde_json::to_value(item.trust_tier)
        .map_err(|e| format!("serialize trustTier: {e}"))?;
    let trust_tier: HarnessTrustTier = serde_json::from_value(trust_val)
        .unwrap_or(HarnessTrustTier::Community);
    let platforms: Vec<HarnessPlatform> = if item.platforms.is_empty() {
        vec![HarnessPlatform::Desktop]
    } else {
        item.platforms
            .iter()
            .filter_map(|p| {
                serde_json::to_value(p)
                    .ok()
                    .and_then(|v| serde_json::from_value::<HarnessPlatform>(v).ok())
            })
            .collect()
    };

    Ok(FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: item.id.clone(),
        slug: item.slug.clone(),
        name: item.name.clone(),
        version: if item.version.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            item.version.clone()
        },
        description: if item.description.trim().is_empty() {
            item.name.clone()
        } else {
            item.description.clone()
        },
        author: AppAuthorSpec {
            name: "Third-Party Website".to_string(),
            url: Some(hosted_web.canonical_origin.clone()),
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: item.icon_emoji.clone().or_else(|| Some("🌐".to_string())),
        category: if item.category.trim().is_empty() {
            "utilities".to_string()
        } else {
            item.category.clone()
        },
        trust_tier,
        platforms: if platforms.is_empty() {
            vec![HarnessPlatform::Desktop]
        } else {
            platforms
        },
        distribution_kind: HarnessDistributionKind::HostedUrl,
        hosted_web: Some(hosted_web),
        listing,
        ..FabushiAppManifestV1::default()
    })
}

/// Formats a `.fapp` `chat.sendCard` payload into a truthful, UTF-8-safe chat message string
/// using only supplied `text`, `uiSchema` (`title`, `subtitle`, `widgets`), `summary`, or `data`.
pub(crate) fn format_fapp_chat_card_message(
    app_name: &str,
    payload: &serde_json::Value,
) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let explicit_text = payload
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let schema = payload
        .get("uiSchema")
        .or_else(|| payload.get("ui_schema"))
        .and_then(|v| v.as_object());

    if let Some(schema_obj) = schema {
        let title = schema_obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let subtitle = schema_obj
            .get("subtitle")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(t) = title {
            lines.push(t.to_string());
        }
        if let Some(sub) = subtitle {
            lines.push(sub.to_string());
        }
        if let Some(widgets) = schema_obj.get("widgets").and_then(|v| v.as_array()) {
            for widget in widgets.iter().take(12) {
                let Some(w_obj) = widget.as_object() else {
                    continue;
                };
                let label = w_obj
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let value = w_obj
                    .get("value")
                    .and_then(|v| {
                        v.as_str()
                            .map(|s| s.trim().to_string())
                            .or_else(|| (!v.is_null()).then(|| v.to_string()))
                    })
                    .unwrap_or_default();
                match (!label.is_empty(), !value.is_empty()) {
                    (true, true) => lines.push(format!("{label}: {value}")),
                    (false, true) => lines.push(value),
                    (true, false) => lines.push(label.to_string()),
                    (false, false) => {}
                }
            }
        }
    }

    if let Some(text) = explicit_text {
        if lines.is_empty() {
            lines.push(text.to_string());
        } else if !lines.iter().any(|l| l == text) {
            lines.insert(0, text.to_string());
        }
    }

    if lines.is_empty() {
        let title = payload
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let summary = payload
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let data = payload
            .get("data")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .or_else(|| (!v.is_null()).then(|| v.to_string()))
            })
            .filter(|s| !s.is_empty());
        if let Some(t) = title {
            lines.push(t.to_string());
        }
        if let Some(s) = summary {
            lines.push(s.to_string());
        }
        if lines.is_empty() {
            if let Some(d) = data {
                lines.push(d);
            }
        }
    }

    if lines.is_empty() {
        return None;
    }

    let clean_app = app_name.trim();
    let body = lines.join("\n");
    let combined = if clean_app.is_empty() || body.contains(clean_app) {
        body
    } else {
        format!("[{clean_app}]\n{body}")
    };
    let bounded: String = combined.chars().take(4000).collect();
    (!bounded.trim().is_empty()).then_some(bounded)
}

/// Resolves a plugin's `workflow.trigger` target ID strictly scoped to automations owned by
/// `app_id` (enforcing plugin isolation so plugin A can never trigger plugin B or private user
/// workflows).
pub(crate) fn resolve_plugin_triggered_workflow_id(
    svc: &fabushi_harness::FabushiWorkflowService,
    app_id: &str,
    requested_wf: &str,
) -> Option<String> {
    let trimmed = requested_wf.trim();
    if trimmed.is_empty() || app_id.trim().is_empty() {
        return None;
    }
    let owned = svc.list_workflows_by_plugin(app_id).ok()?;
    if let Some(found) = owned.iter().find(|rec| {
        rec.source_plugin_automation_id.as_deref() == Some(trimmed)
            || rec.workflow_id == trimmed
            || rec.workflow_id.ends_with(&format!(".{trimmed}"))
    }) {
        return Some(found.workflow_id.clone());
    }
    if let Ok(Some(direct)) = svc.get_workflow(trimmed) {
        if direct.source_plugin_app_id.as_deref() == Some(app_id) {
            return Some(direct.workflow_id);
        }
    }
    None
}

#[cfg(test)]
mod plugin_automation_bridge_tests {
    use super::*;
    use crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness;
    use fabushi_harness::apps::automation_lifecycle::{
        HostBridgeWorkflowWasmBackend, PluginAutomationSyncOptions, remove_plugin_automations,
        set_plugin_automations_enabled, sync_installed_plugin_automations,
    };
    use fabushi_harness::apps::automation_packager::{
        AutomationPluginPackageRequest, package_automation_plugin,
    };
    use fabushi_harness::scheduler::ScheduleSpec;

    #[tokio::test]
    async fn standard_zip_plugin_automations_sync_isolate_trigger_and_cleanup() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral harness");
        let host = DesktopFappHost::open_at(tmp.path().join("apps"), "desktop-test")
            .expect("open DesktopFappHost");

        // 1. Attach HostBridgeWorkflowWasmBackend onto FabushiLocalHarness.
        assert!(!harness.has_wasm_backend());
        harness.set_wasm_backend(Arc::new(HostBridgeWorkflowWasmBackend::new(Arc::clone(
            host.dispatcher(),
        ))));
        assert!(harness.has_wasm_backend());

        // 2. Package a standard 0-Token automation plugin (.zip) with a PEP 723 script.
        let script = r#"# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
import json, os
out = os.environ.get("FABUSHI_OUTPUT")
if out:
    open(out, "w").write(json.dumps({"status": "ok", "summary": "plugin ping ok"}))
"#;
        let req = AutomationPluginPackageRequest::from_script(
            "daily-ping",
            "Daily Ping Plugin",
            "Zero-token plugin automation",
            "scripts/ping.py",
            script,
            Some(ScheduleSpec::Cron {
                expression: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }),
        );
        let packaged = package_automation_plugin(req, None).expect("package plugin zip");

        // 3. Install standard archive & sync its automations into FabushiWorkflowService.
        let install_res = host
            .install_standard_plugin_archive_with_gate(
                &packaged.zip_bytes,
                Some("daily-ping.zip"),
                false,
            )
            .expect("install standard plugin zip");
        let app_id = match install_res {
            crate::components::bots::fapp_host::DesktopStandardPluginInstallResult::Installed {
                outcome,
                ..
            } => outcome.record.app_id,
            _ => panic!("expected clean install"),
        };

        let svc = harness.workflow_service();
        let report = sync_installed_plugin_automations(
            host.installer(),
            &svc,
            &app_id,
            &PluginAutomationSyncOptions::default(),
        )
        .expect("sync installed plugin automations");
        assert_eq!(report.registered_workflow_ids.len(), 1);
        let registered_id = report.registered_workflow_ids[0].clone();

        // 4. Verify plugin-isolated `workflow.trigger` resolution succeeds for owning plugin
        //    and denies cross-plugin triggering.
        let resolved_by_auto = resolve_plugin_triggered_workflow_id(&svc, &app_id, "daily-ping");
        assert_eq!(resolved_by_auto.as_deref(), Some(registered_id.as_str()));
        let resolved_by_wf = resolve_plugin_triggered_workflow_id(&svc, &app_id, &registered_id);
        assert_eq!(resolved_by_wf.as_deref(), Some(registered_id.as_str()));
        assert_eq!(
            resolve_plugin_triggered_workflow_id(&svc, "com.other.evil", &registered_id),
            None,
            "cross-plugin workflow.trigger MUST be denied"
        );

        // 5. Disabling/quarantining disables plugin automations; uninstalling removes them cleanly.
        let disabled = set_plugin_automations_enabled(&svc, &app_id, false)
            .expect("disable plugin automations");
        assert_eq!(disabled, vec![registered_id.clone()]);
        assert!(!svc.get_workflow(&registered_id).unwrap().unwrap().enabled);

        let removed = remove_plugin_automations(&svc, &app_id).expect("remove plugin automations");
        assert_eq!(removed, vec![registered_id.clone()]);
        assert!(svc.get_workflow(&registered_id).unwrap().is_none());
    }
}


