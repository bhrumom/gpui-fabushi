//! Entity observer bindings, WebSocket connection status monitoring, and event handlers
//! for `AuthWizardView`, `SettingsRouter`, and workspace panels in `AppShell`.

use std::future::Future;
use std::sync::Arc;

use gpui::{AppContext, AsyncApp, ClipboardItem, Context, Entity, WeakEntity};
use gpui_telegram_client::{BillingClient, ConnectionStatus, IntegrationsClient, TelegramClient};
use gpui_telegram_proto::billing::{BillingPlanId, CheckoutRequest};
use gpui_telegram_proto::contracts::auth::{
    TwoFactorSetRequest, UpdateProfileRequest as ProtoUpdateProfileRequest,
};
use gpui_telegram_proto::contracts::chats::ChatFolderDto;
use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;

use crate::i18n::tr_str;
use crate::views::app_shell::shell_state::should_switch_to_chats_on_sidebar_selection;
use crate::views::app_shell::shell_theme::toggle_desktop_theme_mode;
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::app_shell::window_connecting_widget::ConnectionStatus as BannerConnectionStatus;
use crate::views::auth::AuthWizardEvent;
use crate::views::boxes::modal_types::{ActiveTextField, ModalDialogKind};
use crate::views::chat_sidebar::{
    AddContactKind, CategorizedSearchResult, CreationInputField, SidebarCreationModal,
};
use crate::views::composer::bot_keyboard::BotKeyboardButtonKind;
use crate::views::composer::limit_tray::LimitTrayEvent;
use crate::views::content_hub::{ContentHubInputTarget, MarketplaceNavTab, MarketplaceRoute};
use crate::views::drawer::inspector_tabs::{
    BotConfigFocusField, InspectorAction, InspectorSubpage, InspectorTab,
};
use crate::views::global_tasks_workspace::StudioInputTarget;
use crate::views::nav_rail::NavDestination;
use crate::views::settings::{
    SettingsPluginsEvent, SettingsPluginsTab, SettingsRouterEvent,
    sections::{BillingCenterTab, settings_billing::format_usd_micros},
    settings_type::SettingsSectionType,
};
use crate::views::app_shell::shell_bot_browser::ActiveBotExecutionSurface;
use crate::views::shell::{ActiveWorkspacePanel, AppShell, toggled_language_code};
use crate::views::stage::session_hud::{ExecutionLocationHudState, SessionHudAction};
use crate::views::usage_dialog::{UsageDialogEvent, UsageDialogView};

fn other_input_owns_ime(shell: &AppShell, cx: &gpui::App) -> bool {
    shell.has_active_non_composer_ime_owner(cx)
}

impl AppShell {
    /// Synchronizes the active chat's local/cloud execution surface & workspace info into the
    /// ConversationStage Session HUD pill and popover without redundant redraws.
    pub(crate) fn sync_active_bot_execution_hud_to_stage(&mut self, cx: &mut Context<Self>) {
        let active_chat_id = self.stage.read(cx).active_chat_id;
        let hud_info = active_chat_id
            .and_then(|cid| self.resolve_active_bot_execution_info(cid as i64, cx))
            .map(|info| ExecutionLocationHudState {
                bot_user_id: info.bot_user_id,
                bot_display_name: info.bot_display_name,
                is_local: info.surface == ActiveBotExecutionSurface::Local,
                mode: info.preference,
                locked_to_cloud: info.locked_to_cloud,
                reason: info.reason,
                workspace_path: info.workspace_path,
                credential_summary: info.credential_summary,
            });
        self.stage.update(cx, |st, st_cx| {
            st.set_execution_location(hud_info, st_cx);
        });
    }

    pub(crate) fn spawn_authed_shell_fut<R: 'static, Fut: Future<Output = R> + 'static>(
        &self,
        cx: &mut Context<Self>,
        build_fut: impl FnOnce(ClientCallFence) -> Fut + 'static,
        apply: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let out = build_fut(fence.clone()).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                apply(shell, out, cx);
            });
        })
        .detach();
    }

    fn sync_auth_wizard_visuals(&self, cx: &mut Context<Self>) {
        let (pal, is_zh) = (self.theme_state.palette, self.theme_state.is_chinese_locale);
        self.auth_wizard.update(cx, |w, wcx| {
            w.apply_theme_and_locale(pal, is_zh);
            wcx.notify();
        });
    }

    pub fn enqueue_localized_toast(
        &mut self,
        zh: &'static str,
        en: &'static str,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let msg = tr_str(self.active_lang_id(), zh, en);
        self.show_toast(msg, duration_ms, cx);
    }

    pub fn enqueue_localized_non_chat_toast(
        &mut self,
        zh: &'static str,
        en: &'static str,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let msg = tr_str(self.active_lang_id(), zh, en);
        self.show_non_chat_toast(msg, duration_ms, cx);
    }

    /// Wires all child view subscriptions, entity observers, and the WS status monitor.
    pub(crate) fn wire_workspace_observers(&self, cx: &mut Context<Self>) {
        cx.subscribe(&self.auth_wizard, |shell, _, ev, cx| {
            shell.handle_auth_wizard_event(ev, cx)
        })
        .detach();
        let mut prev_auth_target = {
            let w = self.auth_wizard.read(cx);
            (
                w.editing_server_url,
                w.login_step,
                w.auth_wizard_tab,
                w.active_login_field,
            )
        };
        cx.observe(&self.auth_wizard, move |shell, wizard, cx| {
            let cur_target = {
                let w = wizard.read(cx);
                (
                    w.editing_server_url,
                    w.login_step,
                    w.auth_wizard_tab,
                    w.active_login_field,
                )
            };
            if shell.overlays.login_modal_open && cur_target != prev_auth_target {
                let wizard_dirty = {
                    let w = wizard.read(cx);
                    w.ime.ime_preedit.is_some()
                        || w.ime.just_committed_ime
                        || w.ime.last_ime_commit_at.is_some()
                };
                if wizard_dirty {
                    wizard.update(cx, |w, wcx| {
                        w.ime.clear_ime_state();
                        wcx.notify();
                    });
                }
                let shell_dirty = shell.ime.ime_preedit.is_some()
                    || shell.ime.just_committed_ime
                    || shell.ime.last_ime_commit_at.is_some();
                if shell_dirty {
                    shell.ime.clear_ime_state();
                    cx.notify();
                }
            }
            prev_auth_target = cur_target;
        })
        .detach();
        cx.subscribe(&self.settings_router, |shell, _, ev, cx| {
            shell.handle_settings_router_event(ev, cx);
        })
        .detach();
        cx.subscribe(&self.apple_sidebar, |shell, _, ev, cx| {
            shell.handle_apple_sidebar_event(ev, cx);
        })
        .detach();
        cx.subscribe(&self.content_hub, |shell, _, ev, cx| {
            shell.handle_content_hub_event(ev, cx);
        })
        .detach();
        let (
            mut prev_pub_open,
            mut prev_pub_field,
            mut prev_pub_queue,
            mut prev_hub_input,
            mut prev_game_needs_ticks,
        ) = {
            let h = self.content_hub.read(cx);
            (
                h.publish_modal.is_open,
                h.publish_modal.focused_field,
                h.publish_modal.is_showing_reviewer_queue(),
                h.active_input,
                h.active_game
                    .as_ref()
                    .is_some_and(|g| g.needs_realtime_ticks()),
            )
        };
        let mut prev_hub_shell_fp: Option<u64> = None;
        cx.observe(&self.content_hub, move |shell, hub, cx| {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let in_hub_panel = matches!(shell.active_panel, ActiveWorkspacePanel::ContentHub(_));
            let (
                cur_pub_open,
                cur_pub_field,
                cur_pub_queue,
                cur_hub_input,
                pub_close_pending_clear,
                cur_pub_owns_preedit,
                cur_hub_owns_preedit,
                cur_game_needs_ticks,
                hub_shell_fp,
            ) = hub.update(cx, |h, _| {
                let eff_hub = if h.has_focused_input(in_hub_panel) {
                    h.active_input
                } else {
                    ContentHubInputTarget::None
                };
                let pending_clear = if prev_pub_open && !h.publish_modal.is_open {
                    std::mem::take(&mut h.publish_modal.pending_close_ime_clear)
                } else {
                    false
                };
                let pub_owns_pre = h.publish_modal.is_open
                    && h.publish_modal.focused_field.is_some_and(|f| {
                        h.publish_modal
                            .field(f)
                            .ime_preedit
                            .as_deref()
                            .is_some_and(|p| !p.is_empty())
                    });
                let hub_owns_pre = match eff_hub {
                    ContentHubInputTarget::CreationsSearch => h
                        .creations_search
                        .ime_preedit
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
                    ContentHubInputTarget::CatalogSearch => h
                        .catalog_search
                        .ime_preedit
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
                    ContentHubInputTarget::QuickDrawerSearch => h
                        .quick_drawer_search
                        .ime_preedit
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
                    ContentHubInputTarget::ReviewTitle => h
                        .review_draft_title
                        .ime_preedit
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
                    ContentHubInputTarget::ReviewBody => h
                        .review_draft_body
                        .ime_preedit
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
                    ContentHubInputTarget::MarketplaceSearch
                    | ContentHubInputTarget::MarketplaceSetupPrimary
                    | ContentHubInputTarget::MarketplaceSetupSecondary
                    | ContentHubInputTarget::MarketplaceCustomName
                    | ContentHubInputTarget::MarketplaceCustomTagline
                    | ContentHubInputTarget::MarketplaceCustomCommand
                    | ContentHubInputTarget::MarketplaceCustomArgs
                    | ContentHubInputTarget::MarketplaceCustomEnv
                    | ContentHubInputTarget::MarketplaceCustomWorkDir
                    | ContentHubInputTarget::MarketplaceCustomUrl
                    | ContentHubInputTarget::MarketplaceCustomHeaders
                    | ContentHubInputTarget::MarketplaceWizardPrimary
                    | ContentHubInputTarget::MarketplaceWizardSecondary
                    | ContentHubInputTarget::MarketplaceWizardCallback
                    | ContentHubInputTarget::MarketplaceGitHubRepoFilter => {
                        h.marketplace.has_any_preedit()
                    }
                    ContentHubInputTarget::MiniAppShortcutUrl
                    | ContentHubInputTarget::MiniAppShortcutTitle
                    | ContentHubInputTarget::MiniAppDomainHost
                    | ContentHubInputTarget::MiniAppAdminNotes => {
                        h.miniapp_gov.has_any_preedit()
                    }
                    ContentHubInputTarget::None => false,
                };
                let game_needs_ticks = h
                    .active_game
                    .as_ref()
                    .is_some_and(|g| g.needs_realtime_ticks());
                let mut fp = DefaultHasher::new();
                h.publish_modal.is_open.hash(&mut fp);
                h.publish_modal.is_showing_reviewer_queue().hash(&mut fp);
                h.publish_modal.review_queue.len().hash(&mut fp);
                h.quick_drawer_open.hash(&mut fp);
                h.active_section.hash(&mut fp);
                std::mem::discriminant(&eff_hub).hash(&mut fp);
                std::mem::discriminant(&h.active_input).hash(&mut fp);
                h.my_creations_revision.hash(&mut fp);
                h.active_game.is_some().hash(&mut fp);
                h.book_reader.is_some().hash(&mut fp);
                h.remote_fapp_catalog.len().hash(&mut fp);
                (
                    h.publish_modal.is_open,
                    h.publish_modal.focused_field,
                    h.publish_modal.is_showing_reviewer_queue(),
                    eff_hub,
                    pending_clear,
                    pub_owns_pre,
                    hub_owns_pre,
                    game_needs_ticks,
                    fp.finish(),
                )
            });
            if !prev_game_needs_ticks && cur_game_needs_ticks {
                shell.start_game_tick_loop_if_needed(cx);
            }
            prev_game_needs_ticks = cur_game_needs_ticks;

            let pub_opening_or_switched = (!prev_pub_open && cur_pub_open)
                || (cur_pub_open
                    && (cur_pub_field != prev_pub_field || cur_pub_queue != prev_pub_queue));
            let pub_closing_with_clear = prev_pub_open && !cur_pub_open && pub_close_pending_clear;
            let pub_changed = pub_opening_or_switched || pub_closing_with_clear;
            let mut shell_dirty = pub_changed || cur_hub_input != prev_hub_input;
            if pub_changed && shell.is_publish_review_modal_unoccluded(cx) {
                if pub_opening_or_switched {
                    shell.blur_community_if_focused(cx);
                }
                if !(pub_opening_or_switched && cur_pub_owns_preedit) {
                    shell.clear_all_ime_preedits(cx);
                }
            } else if !pub_changed
                && cur_hub_input != prev_hub_input
                && shell.is_base_workspace_unoccluded(cx)
            {
                if cur_hub_input != ContentHubInputTarget::None {
                    shell.blur_community_if_focused(cx);
                }
                if !cur_hub_owns_preedit {
                    let should_clear = shell.is_content_hub_input_active(cx)
                        || (cur_hub_input == ContentHubInputTarget::None
                            && prev_hub_input != ContentHubInputTarget::None
                            && !other_input_owns_ime(shell, cx));
                    if should_clear {
                        shell.clear_all_ime_preedits(cx);
                    }
                }
            }
            prev_pub_open = cur_pub_open;
            prev_pub_field = cur_pub_field;
            prev_pub_queue = cur_pub_queue;
            prev_hub_input = cur_hub_input;
            if prev_hub_shell_fp != Some(hub_shell_fp) {
                prev_hub_shell_fp = Some(hub_shell_fp);
                shell_dirty = true;
            }
            if shell_dirty {
                cx.notify();
            }
        })
        .detach();
        cx.observe_self(|shell, cx| {
            shell.ensure_video_pip_ticker_if_playing(cx);
        })
        .detach();

        self.spawn_ws_status_observer(cx);
        self.spawn_idle_auto_lock_observer(cx);
        self.spawn_ttl_purge_observer(cx);
        self.spawn_auto_update_loop(cx);
        self.observe_drawer_and_modal_entities(cx);
        self.observe_nav_rail_entity(cx);
        self.observe_sidebar_entity(cx);
        self.observe_stage_composer_inspector_entities(cx);
    }

    fn spawn_idle_auto_lock_observer(&self, cx: &mut Context<Self>) {
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                let mut next_delay = std::time::Duration::from_secs(15);
                loop {
                    app.background_executor().timer(next_delay).await;
                    let delay_opt = weak_shell
                        .update(app, |shell, cx| {
                            if !shell.is_authenticated
                                || shell.overlays.is_passcode_locked
                                || !shell.has_local_passcode_configured()
                                || shell.preferences.auto_lock_seconds == 0
                            {
                                return std::time::Duration::from_secs(300);
                            }
                            let elapsed = shell.overlays.last_user_activity.elapsed().as_secs();
                            let locked = shell.check_idle_auto_lock(elapsed, cx);
                            if locked {
                                std::time::Duration::from_secs(300)
                            } else {
                                let remaining =
                                    shell.preferences.auto_lock_seconds.saturating_sub(elapsed);
                                std::time::Duration::from_secs(remaining.clamp(5, 60))
                            }
                        })
                        .ok();
                    let Some(delay) = delay_opt else {
                        break;
                    };
                    next_delay = delay;
                }
            },
        )
        .detach();
    }

    fn spawn_ttl_purge_observer(&self, cx: &mut Context<Self>) {
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                let mut next_delay = std::time::Duration::from_secs(10);
                loop {
                    app.background_executor().timer(next_delay).await;
                    let delay_opt = weak_shell
                        .update(app, |shell, cx| {
                            if !shell.is_authenticated {
                                return std::time::Duration::from_secs(300);
                            }
                            let now_ms = chrono::Utc::now().timestamp_millis();
                            let earliest_store = shell.client.local_store.earliest_ttl_expiry_ms();
                            let earliest_stage = shell
                                .stage
                                .read(cx)
                                .message_expirations
                                .values()
                                .copied()
                                .min();
                            let earliest = match (earliest_store, earliest_stage) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (Some(a), None) | (None, Some(a)) => Some(a),
                                (None, None) => None,
                            };
                            let Some(earliest_ms) = earliest else {
                                return std::time::Duration::from_secs(300);
                            };
                            if earliest_ms > now_ms {
                                let wait_ms = ((earliest_ms - now_ms) as u64).clamp(1_000, 300_000);
                                return std::time::Duration::from_millis(wait_ms);
                            }

                            let _ = shell.purge_expired_messages_now(now_ms, cx);

                            let next_store = shell.client.local_store.earliest_ttl_expiry_ms();
                            let next_stage = shell
                                .stage
                                .read(cx)
                                .message_expirations
                                .values()
                                .copied()
                                .min();
                            let next_earliest = match (next_store, next_stage) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (Some(a), None) | (None, Some(a)) => Some(a),
                                (None, None) => None,
                            };
                            match next_earliest {
                                None => std::time::Duration::from_secs(300),
                                Some(exp_ms) => {
                                    let wait_ms =
                                        exp_ms.saturating_sub(now_ms).clamp(1_000, 300_000) as u64;
                                    std::time::Duration::from_millis(wait_ms)
                                }
                            }
                        })
                        .ok();
                    let Some(delay) = delay_opt else {
                        break;
                    };
                    next_delay = delay;
                }
            },
        )
        .detach();
    }

    /// Purges expired self-destructing messages across `LocalStore`, `ConversationStage`,
    /// and `ShellE2eeState` decrypted plaintext cache (memory + disk).
    pub fn purge_expired_messages_now(&mut self, now_ms: i64, cx: &mut Context<Self>) -> usize {
        let purged_store = self.client.local_store.purge_expired_messages(now_ms);
        let mut purged_stage_count = 0usize;
        let mut expired_stage_ids: Vec<u64> = Vec::new();
        for (cid, mids) in &purged_store {
            let cid_u64 = u64::try_from(cid.0).unwrap_or(0);
            let del_ids: Vec<u64> = mids
                .iter()
                .filter_map(|m| u64::try_from(m.0).ok())
                .collect();
            self.e2ee_state.remove_decrypted_plaintexts(
                (cid_u64 > 0).then_some(cid_u64),
                &del_ids,
                &self.client.local_store,
            );
        }
        self.stage.update(cx, |st, st_cx| {
            for (cid, mids) in &purged_store {
                let cid_u64 = u64::try_from(cid.0).unwrap_or(0);
                let id_set: std::collections::HashSet<u64> = mids
                    .iter()
                    .filter_map(|m| u64::try_from(m.0).ok())
                    .collect();
                if st.active_chat_id == Some(cid_u64) {
                    let b = st.messages.len();
                    st.messages.retain(|m| !id_set.contains(&m.id));
                    purged_stage_count += b.saturating_sub(st.messages.len());
                }
                if let Some(h) = st.chat_histories.get_mut(&cid_u64) {
                    let b = h.len();
                    h.retain(|m| !id_set.contains(&m.id));
                    purged_stage_count += b.saturating_sub(h.len());
                }
            }
            let (stage_n, ids) = st.purge_expired_messages_before_with_ids(now_ms);
            purged_stage_count += stage_n;
            expired_stage_ids = ids;
            if purged_stage_count > 0 {
                st_cx.notify();
            }
        });
        if !expired_stage_ids.is_empty() {
            self.e2ee_state.remove_decrypted_plaintexts(
                None,
                &expired_stage_ids,
                &self.client.local_store,
            );
        }
        let total = purged_stage_count + purged_store.len();
        if total > 0 {
            cx.notify();
        }
        total
    }

    pub(crate) fn stop_settings_mic_test_capture(&mut self, cx: &mut Context<Self>) {
        self.overlays.mic_test_loop_gen = self.overlays.mic_test_loop_gen.wrapping_add(1);
        if self.rtc_talk.active_call_id.is_none()
            && self.rtc_talk.talk_mode_overlay.is_none()
            && self.rtc_talk.voice_recorder.is_recording()
        {
            let _ = self.rtc_talk.voice_recorder.stop();
        }
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref sc) = sr.settings_calls {
                sc.update(scx, |sc, sc_cx| {
                    sc.stop_mic_test_silent();
                    sc_cx.notify();
                });
            }
        });
    }

    /// Spawns a background task monitoring `WsTransport` status changes for the current `self.client`.
    pub(crate) fn spawn_ws_status_observer(&self, cx: &mut Context<Self>) {
        let watched_client = self.client.clone();
        let mut status_rx = watched_client.ws_transport.subscribe_status();
        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            while status_rx.changed().await.is_ok() {
                let status = status_rx.borrow().clone();
                let is_connected = status.is_connected();
                let keep = weak_shell
                    .update(app, |shell, cx| {
                        if !Arc::ptr_eq(&shell.client, &watched_client) {
                            return false;
                        }
                        let was_connected = shell.nav_rail.read(cx).is_connected;
                        let effective_connected = shell.is_authenticated && is_connected;
                        shell.nav_rail.update(cx, |r, _| r.set_connected(effective_connected));
                        if !shell.is_authenticated {
                            shell
                                .window_runtime
                                .set_connection_status(BannerConnectionStatus::Connected, None);
                            cx.notify();
                            return true;
                        }
                        let banner = match &status {
                            ConnectionStatus::Connected => BannerConnectionStatus::Connected,
                            ConnectionStatus::Connecting => BannerConnectionStatus::Connecting,
                            ConnectionStatus::Reconnecting { .. } => BannerConnectionStatus::Updating,
                            ConnectionStatus::Offline { .. } => BannerConnectionStatus::WaitingForNetwork,
                        };
                        shell.window_runtime.set_connection_status(banner, None);
                        match &status {
                            ConnectionStatus::Connected => {}
                            ConnectionStatus::Connecting => {
                                shell
                                    .window_runtime
                                    .connecting_widget
                                    .set_retry_state(0, None);
                            }
                            ConnectionStatus::Reconnecting {
                                attempt,
                                next_retry_in_secs,
                            } => {
                                shell
                                    .window_runtime
                                    .connecting_widget
                                    .set_retry_state(*attempt, Some(*next_retry_in_secs));
                            }
                            ConnectionStatus::Offline { reason } => {
                                let err = (!reason.trim().is_empty()).then(|| reason.clone());
                                shell.window_runtime.connecting_widget.set_last_error(err);
                            }
                        }
                        shell.sync_connecting_widget_outbox_count();
                        if matches!(
                            banner,
                            BannerConnectionStatus::Connecting
                                | BannerConnectionStatus::Updating
                                | BannerConnectionStatus::ProxyConnecting
                        ) {
                            shell.schedule_connecting_banner_grace_refresh(cx);
                        }
                        if !is_connected {
                            shell.coding_host.registered_for_auth_gen = None;
                        }
                        if is_connected && !was_connected && shell.is_authenticated {
                            if !shell.session_sync.ws_stream_started {
                                shell.start_ws_inbound_stream(cx);
                            }
                            let is_reconnect = shell.session_sync.has_connected_ws_once;
                            shell.session_sync.has_connected_ws_once = true;
                            let chat_list_fresh_in_flight = shell
                                .session_sync
                                .chat_list_in_flight_since
                                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(3));
                            if is_reconnect || !chat_list_fresh_in_flight {
                                shell.refresh_chats(cx);
                            }
                            if let Some(cid) = shell.stage.read(cx).active_chat_id {
                                let history_fresh_in_flight = shell
                                    .session_sync
                                    .history_in_flight_chat
                                    .is_some_and(|(id, t)| {
                                        id == cid && t.elapsed() < std::time::Duration::from_secs(3)
                                    });
                                if is_reconnect || !history_fresh_in_flight {
                                    shell.load_historical_messages(cid, cx);
                                }
                            }
                            if shell.coding_host.registered_for_auth_gen
                                != Some(shell.session_sync.auth_generation)
                            {
                                shell.announce_coding_host_to_server(cx);
                            }
                        }
                        if let ConnectionStatus::Offline { ref reason } = status {
                            if reason.contains("401") || reason.contains("unauthorized") {
                                shell.logout(cx);
                                shell.enqueue_localized_non_chat_toast(
                                    "登录状态已过期，可随时重新登录",
                                    "Session expired — you can sign in again anytime",
                                    3600,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Triggers an immediate WebSocket reconnect, wakes the offline outbox worker,
    /// and resets backoff/error display state on `WindowConnectingWidget`.
    pub fn trigger_manual_reconnect(&mut self, cx: &mut Context<Self>) {
        self.window_runtime
            .connecting_widget
            .set_retry_state(0, None);
        self.window_runtime.connecting_widget.set_last_error(None);
        let _ = self
            .window_runtime
            .connecting_widget
            .take_reconnect_requested();
        self.client.ws_transport.stop();
        self.client.ws_transport.start();
        self.client.outbox_worker().wake();
        self.flush_pending_local_bot_archives(cx);
        self.window_runtime
            .set_connection_status(BannerConnectionStatus::Connecting, None);
        self.sync_connecting_widget_outbox_count();
        self.schedule_connecting_banner_grace_refresh(cx);
        if self.is_authenticated && !self.session_sync.ws_stream_started {
            self.start_ws_inbound_stream(cx);
        }
        cx.notify();
    }

    fn observe_drawer_and_modal_entities(&self, cx: &mut Context<Self>) {
        let mut prev_drawer_open = false;
        cx.observe(&self.main_menu_drawer, move |shell, drawer, cx| {
            let (is_open, cmd, bf, ma, upd) = drawer.update(cx, |d, _| {
                (
                    d.is_open,
                    d.take_command(),
                    d.take_botfather_open(),
                    d.take_miniapps_center(),
                    d.take_trigger_update(),
                )
            });
            if !prev_drawer_open && is_open {
                shell.occlude_browser_for_overlay(cx);
                cx.notify();
            }
            prev_drawer_open = is_open;
            if let Some(cmd) = cmd {
                shell.handle_main_menu_command(cmd, cx);
            }
            if bf {
                shell.open_botfather_chat(cx);
            }
            if ma {
                shell.open_miniapps_center(cx);
            }
            if upd {
                shell.trigger_one_click_update(cx);
            }
        })
        .detach();
        let mut prev_creation_dialog_open = false;
        let mut prev_modal_active = false;
        let mut prev_modal_active_field = ActiveTextField::Primary;
        let mut prev_modal_kind: Option<ModalDialogKind> = None;
        cx.observe(&self.modal_container, move |shell, modal, cx| {
            if let Some(outcome) = modal.update(cx, |m, _| m.take_outcome()) {
                shell.handle_modal_outcome(outcome, cx);
            }
            let (
                cur_modal_active,
                cur_creation_dialog_open,
                cur_modal_active_field,
                cur_modal_kind,
            ) = {
                let mc = modal.read(cx);
                let active = mc.is_modal_active();
                let creation = active
                    && matches!(
                        mc.dialog.kind,
                        Some(
                            ModalDialogKind::NewChannel
                                | ModalDialogKind::NewGroup
                                | ModalDialogKind::AddContact
                                | ModalDialogKind::Contacts
                        )
                    );
                (
                    active,
                    creation,
                    mc.dialog.active_field,
                    mc.dialog.kind.clone(),
                )
            };
            let cur_modal_owns_ime = shell
                .last_ime_modal_snapshot
                .as_ref()
                .is_some_and(|(f, k)| *f == cur_modal_active_field && *k == cur_modal_kind);
            if !prev_modal_active && cur_modal_active {
                if shell.is_modal_container_unoccluded(cx) && !cur_modal_owns_ime {
                    shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                } else {
                    shell.content_hub.update(cx, |h, hcx| {
                        if h.active_input != ContentHubInputTarget::None {
                            h.blur_input();
                            hcx.notify();
                        }
                    });
                }
                shell.sidebar.update(cx, |sb, scx| {
                    if sb.search_focused {
                        sb.search_focused = false;
                        scx.notify();
                    }
                });
                shell.stage.update(cx, |st, stcx| {
                    let mut changed = false;
                    if st.active_bot_card_field.is_some() {
                        st.blur_bot_card_input();
                        changed = true;
                    }
                    if st.search_open {
                        st.search_open = false;
                        changed = true;
                    }
                    if changed {
                        stcx.notify();
                    }
                });
                shell.inspector.update(cx, |ins, icx| {
                    if ins.is_bot_input_active() {
                        ins.blur_bot_input();
                        icx.notify();
                    }
                });
                shell.blur_composer_and_cancel_ime(cx);
                shell.blur_community_if_focused(cx);
                shell.reconcile_chat_scoped_toasts(cx);
            } else if prev_modal_active
                && !cur_modal_active
                && shell.is_modal_container_unoccluded(cx)
            {
                shell.clear_all_ime_preedits(cx);
            } else if prev_modal_active
                && cur_modal_active
                && (cur_modal_active_field != prev_modal_active_field
                    || cur_modal_kind != prev_modal_kind)
                && shell.is_modal_container_unoccluded(cx)
                && !cur_modal_owns_ime
            {
                shell.clear_all_ime_preedits(cx);
            }
            prev_modal_active = cur_modal_active;
            prev_modal_active_field = cur_modal_active_field;
            prev_modal_kind = cur_modal_kind;
            if !prev_creation_dialog_open && cur_creation_dialog_open {
                shell.enter_compose_or_modal_isolation(cx);
            } else if prev_creation_dialog_open
                && !cur_creation_dialog_open
                && !shell.is_compose_or_creation_modal_active(cx)
            {
                shell.exit_compose_or_modal_isolation(true, cx);
            }
            if !cur_modal_active {
                shell.community_pending_share = None;
            }
            prev_creation_dialog_open = cur_creation_dialog_open;
        })
        .detach();
        let mut prev_studio_input = self.tasks_workspace.read(cx).active_input;
        let mut prev_studio_tab = self.tasks_workspace.read(cx).tab;
        cx.observe(&self.tasks_workspace, move |shell, tw, cx| {
            let (cur_input, cur_tab, act) =
                tw.update(cx, |w, _| (w.active_input, w.tab, w.take_action()));
            if shell.is_tasks_workspace_unoccluded(cx)
                && (cur_input != prev_studio_input
                    || (prev_studio_input != StudioInputTarget::None && cur_tab != prev_studio_tab))
            {
                shell.clear_all_ime_preedits(cx);
            }
            prev_studio_input = cur_input;
            prev_studio_tab = cur_tab;
            if let Some(act) = act {
                shell.handle_tasks_workspace_action(act, cx);
            }
        })
        .detach();
    }

    fn observe_nav_rail_entity(&self, cx: &mut Context<Self>) {
        cx.observe(&self.nav_rail, |shell, rail, cx| {
            let (
                mut dest,
                logout_req,
                trigger,
                menu_req,
                archive_req,
                theme_req,
                folder_req,
                fapp_launch_req,
            ) = rail.update(cx, |r, _| {
                let f = r.selected_folder_requested.take().and_then(|fid| {
                    r.custom_folders
                        .iter()
                        .find(|i| i.folder_id == fid)
                        .map(|i| i.title.clone())
                });
                (
                    r.active_destination,
                    r.logout_requested,
                    r.trigger_counter,
                    std::mem::take(&mut r.menu_open_requested),
                    std::mem::take(&mut r.archive_open_requested),
                    std::mem::take(&mut r.theme_toggle_requested),
                    f,
                    r.take_pending_fapp_launch_id(),
                )
            });
            if let Some(app_id) = fapp_launch_req {
                shell.last_handled_nav_trigger = trigger;
                let _ = shell.launch_installed_fapp_offline(&app_id, cx);
                return;
            }
            if menu_req {
                shell.toggle_account_popover(cx);
                if shell.sidebar.read(cx).is_account_popover_open
                    && shell.is_account_popover_unoccluded(cx)
                {
                    shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    shell.blur_composer_and_cancel_ime(cx);
                    shell.blur_community_if_focused(cx);
                }
                cx.notify();
            }
            if archive_req {
                shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                shell.cleanup_settings_panel_if_active(cx);
                shell.leave_browser_panel_if_active(cx);
                shell.leave_community_panel_if_active(cx);
                shell.active_panel = ActiveWorkspacePanel::Chats;
                shell.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                dest = NavDestination::Chats;
                shell.sync_apple_sidebar_to_active_panel(cx);
                shell.sidebar.update(cx, |sb, _| {
                    sb.is_archived_expanded = !sb.is_archived_expanded
                });
                cx.notify();
            }
            if theme_req {
                let next = toggle_desktop_theme_mode(shell.theme_state.theme_mode);
                shell.apply_theme_selection(next, None, None, cx);
                shell.sidebar.update(cx, |_, sb_cx| sb_cx.notify());
            }
            if let Some(folder_title) = folder_req {
                shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                shell.cleanup_settings_panel_if_active(cx);
                shell.leave_browser_panel_if_active(cx);
                shell.leave_community_panel_if_active(cx);
                shell.active_panel = ActiveWorkspacePanel::Chats;
                shell.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                dest = NavDestination::Chats;
                shell.sync_apple_sidebar_to_active_panel(cx);
                shell.sidebar.update(cx, |sb, sb_cx| {
                    sb.select_folder(folder_title);
                    sb_cx.notify();
                });
                cx.notify();
            }
            if logout_req {
                rail.update(cx, |r, _| {
                    r.logout_requested = false;
                    r.is_connected = false;
                });
                shell.logout(cx);
                return;
            }
            if shell.last_handled_nav_trigger == trigger
                && shell.last_handled_nav_dest == Some(dest)
            {
                return;
            }
            shell.last_handled_nav_trigger = trigger;
            shell.activate_nav_destination(dest, cx);
        })
        .detach();
    }

    fn observe_sidebar_entity(&self, cx: &mut Context<Self>) {
        let mut prev_overlay_open = false;
        let mut prev_search_focused = false;
        let mut prev_contacts_modal_open = false;
        let mut prev_creation_key: Option<(
            SidebarCreationModal,
            AddContactKind,
            CreationInputField,
        )> = None;
        let mut prev_account_popover_open = false;
        let mut prev_compose_open = false;
        let mut prev_compose_title_focused = false;
        let mut prev_compose_or_modal = false;
        let mut prev_compose_query = String::new();
        let mut prev_sidebar_badge_sig: Option<(u32, usize)> = None;
        cx.observe(&self.sidebar, move |shell, sb, cx| {
            let (
                selected_dialog,
                selection_rev,
                story_peer,
                story_uid,
                open_create_story,
                search_focused,
                has_creation_modal,
                pending_contact,
                pending_group,
                search_query,
                search_cat,
                search_seq,
                open_menu,
                open_new_channel,
                context_action,
                is_collapsed,
                collapse_rev,
                open_botfather,
                install_open_app,
                open_app_only,
                open_bot_profile,
                launch_dialog_miniapp,
                open_search_hit,
                pending_forum_action,
                pending_drop_tab_to_chat,
            ) = sb.update(cx, |s, _| {
                (
                    s.selected_dialog().cloned(),
                    s.selection_revision,
                    s.story_clicked_peer.take(),
                    s.story_clicked_user_id.take(),
                    std::mem::take(&mut s.pending_open_create_story),
                    s.search_focused,
                    s.active_creation_modal.is_some(),
                    s.pending_add_contact_request.take(),
                    s.pending_create_group_request.take(),
                    s.search_query.clone(),
                    s.active_search_category.clone(),
                    s.search_request_seq,
                    s.take_open_main_menu_requested(),
                    s.take_pending_open_new_channel(),
                    s.take_pending_context_action(),
                    s.is_collapsed,
                    s.collapse_state_revision,
                    std::mem::take(&mut s.pending_open_botfather),
                    s.pending_install_open_miniapp.take(),
                    s.pending_open_miniapp_only.take(),
                    s.pending_open_bot_profile.take(),
                    s.pending_launch_dialog_miniapp.take(),
                    s.pending_open_search_hit.take(),
                    s.take_pending_forum_action(),
                    s.pending_drop_tab_to_chat.take(),
                )
            });
            let mut shell_dirty = false;
            if let Some((payload, target_chat_id)) = pending_drop_tab_to_chat {
                shell.handle_drop_tab_to_chat(payload, target_chat_id, None, cx);
                shell_dirty = true;
            }
            if let Some(forum_act) = pending_forum_action {
                shell.handle_sidebar_forum_action(forum_act, cx);
                shell_dirty = true;
            }
            if open_botfather {
                shell.open_botfather_chat(cx);
                shell_dirty = true;
            }
            if let Some(app_item) = install_open_app {
                shell.install_and_launch_miniapp(app_item, cx);
                shell_dirty = true;
            }
            if let Some(app_item) = open_app_only {
                if app_item.is_installed {
                    shell.launch_miniapp(
                        &app_item.bot_username,
                        &app_item.short_name,
                        app_item.companion_chat_id,
                        MiniAppLaunchMode::DirectLink,
                        None,
                        cx,
                    );
                } else {
                    shell.install_and_launch_miniapp(app_item, cx);
                }
                shell_dirty = true;
            }
            if let Some(bot_un) = open_bot_profile {
                shell.open_bot_profile_popup(&bot_un, cx);
                shell_dirty = true;
            }
            if let Some((cid, uri)) = launch_dialog_miniapp {
                let _ = shell.launch_miniapp_from_uri(
                    &uri,
                    Some(cid),
                    MiniAppLaunchMode::MainMiniApp,
                    cx,
                );
                shell_dirty = true;
            }
            if let Some(hit) = open_search_hit {
                shell.handle_sidebar_search_hit(hit, cx);
                shell_dirty = true;
            }
            if collapse_rev != shell.overlays.last_sidebar_collapse_revision {
                shell.overlays.last_sidebar_collapse_revision = collapse_rev;
                shell.update_preferences(cx, |p| p.appearance.sidebar_collapsed = is_collapsed);
                shell_dirty = true;
            }
            if open_menu {
                shell.toggle_account_popover(cx);
                shell_dirty = true;
            }
            let (
                sb_popup,
                cur_overlay_open,
                contacts_modal_open,
                account_popover_open,
                mut cur_compose_open,
                cur_compose_title_focused,
                cur_compose_query,
                cur_creation_key,
            ) = {
                let s = shell.sidebar.read(cx);
                let overlay_open = s.is_contacts_modal_open
                    || s.active_creation_modal.is_some()
                    || s.is_account_popover_open;
                (
                    s.is_plus_menu_open || overlay_open,
                    overlay_open,
                    s.is_contacts_modal_open,
                    s.is_account_popover_open,
                    s.is_plus_menu_open,
                    s.compose_title_focused,
                    s.compose_recipient_query.clone(),
                    s.active_creation_modal
                        .map(|m| (m, s.contact_kind, s.active_creation_field)),
                )
            };
            if !prev_overlay_open && cur_overlay_open {
                shell.occlude_browser_for_overlay(cx);
                shell.blur_community_if_focused(cx);
                shell_dirty = true;
            }
            if !prev_compose_open && cur_compose_open {
                if shell.theme_state.palette.is_apple_style()
                    && shell.active_panel != ActiveWorkspacePanel::Chats
                {
                    shell.cleanup_settings_panel_if_active(cx);
                    shell.leave_browser_panel_if_active(cx);
                    shell.leave_community_panel_if_active(cx);
                    shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    shell.bot_browser.ime_preedit_input_gen = None;
                    shell.community_ime_preedit_input_gen = None;
                    shell.active_panel = ActiveWorkspacePanel::Chats;
                    shell.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                    shell.sync_apple_sidebar_to_active_panel(cx);
                } else {
                    shell.occlude_browser_for_overlay(cx);
                    if !shell.theme_state.palette.is_apple_style() {
                        if shell.is_base_workspace_unoccluded(cx) {
                            shell.occlude_community_for_overlay(cx);
                        } else {
                            shell.blur_community_if_focused(cx);
                        }
                    }
                }
                shell_dirty = true;
            } else if cur_compose_open
                && shell.theme_state.palette.is_apple_style()
                && shell.active_panel != ActiveWorkspacePanel::Chats
            {
                shell.sidebar.update(cx, |sb, scx| {
                    sb.cancel_compose_mode();
                    scx.notify();
                });
                if shell.composer.read(cx).is_compose_isolated
                    && !shell.is_compose_or_creation_modal_active(cx)
                {
                    shell.exit_compose_or_modal_isolation(true, cx);
                } else {
                    shell.sync_compose_state_to_composer(true, cx);
                }
                cur_compose_open = false;
                shell_dirty = true;
            }
            if !prev_search_focused
                && search_focused
                && shell.active_panel == ActiveWorkspacePanel::Browser
            {
                shell.ime.clear_preedit();
                shell.bot_browser.ime_preedit_input_gen = None;
                if let Some(ref bw) = shell.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        if w.active_input != crate::views::browser::ActiveBrowserInput::None {
                            w.set_active_input(
                                crate::views::browser::ActiveBrowserInput::None,
                                None,
                                wcx,
                            );
                        }
                    });
                }
                shell_dirty = true;
            }
            if !prev_search_focused
                && search_focused
                && shell.active_panel == ActiveWorkspacePanel::Community
            {
                if shell.community_ime_preedit_input_gen.is_some() {
                    shell.ime.clear_preedit();
                    shell.community_ime_preedit_input_gen = None;
                }
                if let Some(ref cw) = shell.community_workspace {
                    cw.update(cx, |w, wcx| {
                        w.blur_active_input(wcx);
                    });
                }
                if shell.is_base_workspace_unoccluded(cx)
                    && shell.content_hub.read(cx).active_input
                        == ContentHubInputTarget::QuickDrawerSearch
                {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.blur_input();
                        hcx.notify();
                    });
                }
                shell_dirty = true;
            }
            if sb_popup && shell.stage.read(cx).more_menu_open {
                shell.stage.update(cx, |st, st_cx| {
                    st.more_menu_open = false;
                    st.ttl_submenu_open = false;
                    st_cx.notify();
                });
                shell_dirty = true;
            }
            if open_new_channel {
                if shell.require_auth_or_prompt_login(
                    "登录后即可创建频道",
                    "Sign in to create a channel",
                    cx,
                ) {
                    let title = tr_str(shell.active_lang_id(), "新建频道", "New Channel");
                    shell.open_modal_dialog(title, ModalDialogKind::NewChannel, 420.0, 380.0, cx);
                }
                shell_dirty = true;
            }
            if let Some(action) = context_action {
                shell.handle_sidebar_context_action(action, cx);
                shell_dirty = true;
            }
            let chats_unoccluded = shell.is_chats_inline_unoccluded(cx);
            let account_popover_unoccluded = shell.is_account_popover_unoccluded(cx);
            let sidebar_modal_unoccluded = shell.is_sidebar_modal_unoccluded(cx);
            let prev_creation_modal_open = prev_creation_key.is_some();
            let contacts_opening = !prev_contacts_modal_open && contacts_modal_open;
            let creation_opening = !prev_creation_modal_open && has_creation_modal;
            let account_popover_opening = !prev_account_popover_open && account_popover_open;
            let search_opening = !prev_search_focused && search_focused;
            let apple_compose_opening = !prev_compose_open
                && cur_compose_open
                && shell.theme_state.palette.is_apple_style();
            let apple_compose_field_switched = chats_unoccluded
                && prev_compose_open
                && cur_compose_open
                && shell.theme_state.palette.is_apple_style()
                && cur_compose_title_focused != prev_compose_title_focused;
            let creation_modal_closing_unoccluded =
                prev_creation_modal_open && !has_creation_modal && sidebar_modal_unoccluded;
            let contacts_modal_closing_unoccluded = prev_contacts_modal_open
                && !contacts_modal_open
                && sidebar_modal_unoccluded
                && !has_creation_modal;
            let creation_field_switched = prev_creation_key.is_some()
                && cur_creation_key.is_some()
                && sidebar_modal_unoccluded
                && cur_creation_key != prev_creation_key;
            let inline_or_popover_closing =
                (account_popover_unoccluded && prev_account_popover_open && !account_popover_open)
                    || (chats_unoccluded
                        && ((prev_compose_open && !cur_compose_open)
                            || (prev_search_focused && !search_focused)));

            let global_modal_opening =
                sidebar_modal_unoccluded && (contacts_opening || creation_opening);
            let global_popover_opening = account_popover_unoccluded && account_popover_opening;
            let global_overlay_active =
                sidebar_modal_unoccluded && (has_creation_modal || contacts_modal_open);
            let inline_chats_opening =
                chats_unoccluded && (search_opening || apple_compose_opening);
            let sidebar_takes_focus =
                global_overlay_active || global_popover_opening || inline_chats_opening;
            let mut cleared_search_for_overlay = false;
            if sidebar_takes_focus {
                shell.blur_composer_and_cancel_ime(cx);
                let should_blur_hub = if global_overlay_active || global_popover_opening {
                    shell.content_hub.read(cx).active_input != ContentHubInputTarget::None
                } else {
                    shell.content_hub.read(cx).active_input
                        == ContentHubInputTarget::QuickDrawerSearch
                };
                if should_blur_hub {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.blur_input();
                        hcx.notify();
                    });
                    shell.clear_all_ime_preedits(cx);
                    shell_dirty = true;
                }
                if (global_modal_opening || global_popover_opening) && search_focused {
                    shell.sidebar.update(cx, |s, scx| {
                        if s.search_focused {
                            s.search_focused = false;
                            scx.notify();
                        }
                    });
                    cleared_search_for_overlay = true;
                }
            }
            let sidebar_opening =
                global_modal_opening || global_popover_opening || inline_chats_opening;
            if sidebar_opening {
                shell.stage.update(cx, |st, stcx| {
                    let mut changed = false;
                    if st.active_bot_card_field.is_some() {
                        st.blur_bot_card_input();
                        changed = true;
                    }
                    if st.search_open {
                        st.search_open = false;
                        changed = true;
                    }
                    if changed {
                        stcx.notify();
                    }
                });
                shell.inspector.update(cx, |ins, icx| {
                    if ins.is_bot_input_active() {
                        ins.blur_bot_input();
                        icx.notify();
                    }
                });
            }
            if sidebar_opening
                || creation_modal_closing_unoccluded
                || contacts_modal_closing_unoccluded
                || creation_field_switched
                || apple_compose_field_switched
                || (inline_or_popover_closing && !other_input_owns_ime(shell, cx))
            {
                shell.clear_all_ime_preedits(cx);
                shell_dirty = true;
            }
            if let Some(req) = pending_contact {
                if shell.require_auth_or_prompt_login(
                    "登录后即可添加联系人",
                    "Sign in to add contacts",
                    cx,
                ) {
                    shell.dispatch_add_contact(req, cx);
                }
                shell_dirty = true;
            }
            if let Some(req) = pending_group {
                if shell.require_auth_or_prompt_login(
                    "登录后即可创建群聊",
                    "Sign in to create a group",
                    cx,
                ) {
                    shell.dispatch_create_group(req, cx);
                }
                shell_dirty = true;
            }
            if search_focused
                && search_seq > 0
                && shell.session_sync.last_dispatched_search_seq != search_seq
            {
                shell.dispatch_categorized_search(search_query, search_cat, search_seq, cx);
                shell_dirty = true;
            }
            if open_create_story {
                shell.open_global_moments_workspace(true, cx);
                shell_dirty = true;
            }
            if let Some(peer) = story_peer {
                if peer == "__fabushi_open_global_moments__" {
                    shell.open_global_moments_workspace(false, cx);
                } else {
                    shell.open_stories_viewer_for_peer(story_uid, peer, cx);
                }
                shell_dirty = true;
            }
            let cur_compose_or_modal = shell.is_compose_or_creation_modal_active(cx);
            let mut selection_changed = false;
            if should_switch_to_chats_on_sidebar_selection(
                selection_rev,
                &mut shell.overlays.last_sidebar_selection_revision,
                selected_dialog.is_some(),
            ) {
                selection_changed = true;
                if let Some(d) = selected_dialog {
                    shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    shell.cleanup_settings_panel_if_active(cx);
                    shell.leave_browser_panel_if_active(cx);
                    shell.leave_community_panel_if_active(cx);
                    shell.active_panel = ActiveWorkspacePanel::Chats;
                    shell.last_handled_nav_dest = Some(NavDestination::Chats);
                    let nav_trigger = shell.nav_rail.update(cx, |r, rcx| {
                        if r.active_destination != NavDestination::Chats {
                            r.set_active_destination(NavDestination::Chats);
                            rcx.notify();
                        }
                        r.trigger_counter
                    });
                    shell.last_handled_nav_trigger = nav_trigger;
                    shell.sync_apple_sidebar_to_active_panel(cx);
                    let (cur_active_id, cur_title) = {
                        let st = shell.stage.read(cx);
                        (st.active_chat_id, st.chat_title.clone())
                    };
                    let was_isolated = shell.composer.read(cx).is_compose_isolated;
                    if cur_active_id == Some(d.id) {
                        if was_isolated && !cur_compose_or_modal {
                            shell.exit_compose_or_modal_isolation(true, cx);
                        }
                        if cur_title != d.peer_name {
                            shell.sync_selected_chat_inspector_and_stage(d.id, cx);
                        }
                    } else {
                        // Keep `is_compose_isolated == true` across `sync_selected_chat_inspector_and_stage`
                        // so the previous chat's saved draft is never flushed/overwritten with `+` text.
                        shell.sync_selected_chat_inspector_and_stage(d.id, cx);
                        if was_isolated && !cur_compose_or_modal {
                            shell.finish_compose_isolation_for_switched_chat(d.id, cx);
                        } else {
                            shell.clear_compose_isolation_snapshot();
                        }
                    }
                    shell_dirty = true;
                }
            }
            if !prev_compose_or_modal && cur_compose_or_modal {
                if let Some(old_cid) = shell
                    .last_observed_toast_chat_id
                    .or_else(|| shell.stage.read(cx).active_chat_id)
                {
                    if shell
                        .window_runtime
                        .controller
                        .clear_toasts_for_chat(old_cid)
                    {
                        shell.schedule_current_toast_dismiss(cx);
                    }
                }
                shell.enter_compose_or_modal_isolation(cx);
                shell_dirty = true;
            } else if prev_compose_or_modal && !cur_compose_or_modal && !selection_changed {
                shell.exit_compose_or_modal_isolation(true, cx);
                shell_dirty = true;
            }
            if cur_overlay_open
                || prev_overlay_open
                || search_focused != prev_search_focused
                || cur_compose_open != prev_compose_open
                || cur_compose_title_focused != prev_compose_title_focused
                || cur_compose_or_modal != prev_compose_or_modal
                || cur_compose_query != prev_compose_query
            {
                shell_dirty = true;
            }
            prev_overlay_open = cur_overlay_open;
            prev_search_focused = if cleared_search_for_overlay {
                false
            } else {
                search_focused
            };
            prev_contacts_modal_open = contacts_modal_open;
            prev_creation_key = cur_creation_key;
            prev_account_popover_open = account_popover_open;
            prev_compose_open = cur_compose_open;
            prev_compose_title_focused = cur_compose_title_focused;
            prev_compose_or_modal = cur_compose_or_modal;
            prev_compose_query = cur_compose_query;
            let cur_sidebar_badge_sig = {
                let s = shell.sidebar.read(cx);
                (s.total_unread_badge(), s.dialogs.len())
            };
            if prev_sidebar_badge_sig != Some(cur_sidebar_badge_sig) {
                prev_sidebar_badge_sig = Some(cur_sidebar_badge_sig);
                shell.sync_apple_sidebar_badges(cx);
            }
            if shell_dirty {
                cx.notify();
            }
        })
        .detach();
    }

    fn handle_sidebar_search_hit(&mut self, hit: CategorizedSearchResult, cx: &mut Context<Self>) {
        if hit.category.eq_ignore_ascii_case("Apps") {
            let chat_opt = (hit.chat_id > 0).then_some(hit.chat_id);
            if !self.launch_miniapp_from_uri(
                &hit.subtitle,
                chat_opt,
                MiniAppLaunchMode::DirectLink,
                cx,
            ) {
                let found = self
                    .miniapps
                    .catalog_miniapps
                    .iter()
                    .find(|a| {
                        a.title.eq_ignore_ascii_case(&hit.title)
                            || hit
                                .subtitle
                                .to_lowercase()
                                .contains(&a.bot_username.to_lowercase())
                    })
                    .cloned();
                if let Some(app) = found {
                    self.launch_miniapp(
                        &app.bot_username,
                        &app.short_name,
                        app.direct_chat_id.filter(|&id| id > 0).map(|id| id as u64),
                        MiniAppLaunchMode::DirectLink,
                        None,
                        cx,
                    );
                }
            }
        } else if hit.chat_id > 0 && hit.message_id > 0 {
            self.jump_to_chat_message(hit.chat_id, hit.message_id, Some(hit.title), hit.is_bot, cx);
        } else if hit.is_bot {
            let candidate_un = hit
                .subtitle
                .split_whitespace()
                .find(|w| w.starts_with('@'))
                .map(|w| {
                    w.trim_start_matches('@')
                        .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_')
                })
                .filter(|s| !s.is_empty());
            if let Some(un) = candidate_un {
                self.open_bot_chat_by_username(un, cx);
            } else if hit.chat_id > 0 {
                self.open_or_select_chat(hit.chat_id, Some(hit.title), true, cx);
            } else {
                self.open_bot_chat_by_username(&hit.title, cx);
            }
        } else if hit.chat_id > 0 {
            self.open_or_select_chat(hit.chat_id, Some(hit.title), hit.is_bot, cx);
        } else if let Some(un) = hit
            .subtitle
            .split_whitespace()
            .find(|w| w.starts_with('@'))
            .map(|w| {
                w.trim_start_matches('@')
                    .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_')
            })
            .filter(|s| !s.is_empty())
        {
            self.handle_deep_link(&format!("tg://resolve?domain={un}"), cx);
        }
    }

    fn observe_stage_composer_inspector_entities(&self, cx: &mut Context<Self>) {
        let mut prev_stage_search_open = false;
        let mut prev_stage_search_focus_seq = 0u64;
        let mut prev_model_picker_search_focused = false;
        let mut prev_side_chats_search_focused = false;
        let mut prev_card_field: Option<(String, crate::views::stage::cards::BotAssistLoginField)> =
            None;
        let mut prev_stage_chrome_fp: Option<u64> = None;
        cx.observe(&self.stage, move |shell, st, cx| {
            let (
                bot_start_clicked,
                bot_assist_act,
                hud_action,
                cur_card_field,
                cur_chat_id,
                show_bot_start_bar,
                stage_search_open,
                stage_search_focus_seq,
                model_picker_search_focused,
                side_chats_search_focused,
            ) = st.update(cx, |s, _| {
                (
                    std::mem::take(&mut s.pending_bot_start),
                    s.pending_bot_assist_action.take(),
                    s.take_pending_hud_action(),
                    s.active_bot_card_field.clone(),
                    s.active_chat_id,
                    s.show_bot_start_bar,
                    s.search_open,
                    s.search_focus_seq,
                    s.model_picker_open && s.model_picker.search_focused,
                    s.side_chats_popover_open && s.side_chats_search_focused,
                )
            });
            let chats_unoccluded = shell.is_chats_inline_unoccluded(cx);
            let prev_card_active = prev_card_field.is_some();
            let card_input_active = cur_card_field.is_some();
            let stage_search_focused_now = (!prev_stage_search_open && stage_search_open)
                || (stage_search_open && stage_search_focus_seq != prev_stage_search_focus_seq);
            let model_picker_focused_now =
                !prev_model_picker_search_focused && model_picker_search_focused;
            let side_chats_focused_now =
                !prev_side_chats_search_focused && side_chats_search_focused;
            let card_input_opening = !prev_card_active && card_input_active;
            let card_field_switched =
                prev_card_active && card_input_active && cur_card_field != prev_card_field;
            let stage_any_input_focused_now = stage_search_focused_now
                || card_input_opening
                || model_picker_focused_now
                || side_chats_focused_now;
            let stage_input_closing = (prev_stage_search_open && !stage_search_open)
                || (prev_card_active && !card_input_active)
                || (prev_model_picker_search_focused && !model_picker_search_focused)
                || (prev_side_chats_search_focused && !side_chats_search_focused);
            let mut blurred_card_for_search = false;
            let mut blurred_search_for_card = false;
            let mut blurred_model_picker = false;
            let mut blurred_side_chats = false;
            if chats_unoccluded && stage_any_input_focused_now {
                crate::components::ui::notify_caret_activity();
                if shell.content_hub.read(cx).active_input
                    == ContentHubInputTarget::QuickDrawerSearch
                {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.blur_input();
                        hcx.notify();
                    });
                }
                shell.clear_all_ime_preedits(cx);
            } else if chats_unoccluded && card_field_switched {
                crate::components::ui::notify_caret_activity();
                shell.clear_all_ime_preedits(cx);
            } else if chats_unoccluded && stage_input_closing && !other_input_owns_ime(shell, cx) {
                shell.clear_all_ime_preedits(cx);
            }
            if chats_unoccluded && stage_any_input_focused_now {
                shell.sidebar.update(cx, |sb, scx| {
                    if sb.search_focused {
                        sb.search_focused = false;
                        scx.notify();
                    }
                });
                shell.inspector.update(cx, |ins, icx| {
                    if ins.is_bot_input_active() {
                        ins.blur_bot_input();
                        icx.notify();
                    }
                });
                if stage_search_focused_now && card_input_active {
                    st.update(cx, |s, stcx| {
                        s.blur_bot_card_input();
                        stcx.notify();
                    });
                    blurred_card_for_search = true;
                } else if card_input_opening && stage_search_open {
                    st.update(cx, |s, stcx| {
                        s.search_open = false;
                        stcx.notify();
                    });
                    blurred_search_for_card = true;
                }
                if (stage_search_focused_now || card_input_opening || side_chats_focused_now)
                    && model_picker_search_focused
                {
                    st.update(cx, |s, stcx| {
                        s.model_picker.search_focused = false;
                        stcx.notify();
                    });
                    blurred_model_picker = true;
                }
                if (stage_search_focused_now || card_input_opening || model_picker_focused_now)
                    && side_chats_search_focused
                {
                    st.update(cx, |s, stcx| {
                        s.side_chats_search_focused = false;
                        stcx.notify();
                    });
                    blurred_side_chats = true;
                }
            }
            prev_stage_search_open = if blurred_search_for_card {
                false
            } else {
                stage_search_open
            };
            prev_stage_search_focus_seq = stage_search_focus_seq;
            prev_model_picker_search_focused = if blurred_model_picker {
                false
            } else {
                model_picker_search_focused
            };
            prev_side_chats_search_focused = if blurred_side_chats {
                false
            } else {
                side_chats_search_focused
            };
            prev_card_field = if blurred_card_for_search {
                None
            } else {
                cur_card_field
            };
            let mut shell_dirty = bot_start_clicked
                || bot_assist_act.is_some()
                || hud_action.is_some()
                || stage_any_input_focused_now
                || stage_input_closing
                || card_field_switched;
            if let Some(old_cid) = shell.last_observed_toast_chat_id {
                if cur_chat_id != Some(old_cid) {
                    shell
                        .composer
                        .update(cx, |c, _| c.clear_bot_reply_keyboard());
                    shell_dirty = true;
                }
            }
            shell.reconcile_chat_scoped_toasts(cx);
            let is_apple_compose_mode = shell.theme_state.palette.is_apple_style()
                && shell.sidebar.read(cx).is_plus_menu_open;
            if (chats_unoccluded && stage_any_input_focused_now)
                || (!is_apple_compose_mode && show_bot_start_bar)
            {
                shell.blur_composer_and_cancel_ime(cx);
            }
            if bot_start_clicked {
                shell.materialize_prestart_bot_and_start(cx);
            }
            if let Some(act) = bot_assist_act {
                shell.handle_bot_assist_card_action(act, cx);
            }
            if let Some(action) = hud_action {
                match action {
                    SessionHudAction::OpenUsageQuota => {
                        shell.open_live_usage_dialog(cx);
                    }
                    SessionHudAction::SetBotExecutionMode { bot_user_id, mode } => {
                        shell.set_bot_execution_mode(bot_user_id, mode, cx);
                        shell.sync_active_bot_execution_hud_to_stage(cx);
                    }
                    SessionHudAction::OpenExecutionWorkspace(path) => {
                        let trimmed = path.trim();
                        let dir = std::path::Path::new(trimmed);
                        if !trimmed.is_empty() && dir.exists() {
                            crate::views::app_shell::shell_stage_actions::open_path_with_os(
                                dir, false,
                            );
                        } else {
                            let msg = tr_str(
                                shell.active_lang_id(),
                                "工作区目录尚未创建，将在首次本机执行时自动初始化",
                                "Workspace directory has not been created yet; it will initialize on first local turn",
                            )
                            .to_string();
                            shell.show_non_chat_toast(msg, 2800, cx);
                        }
                    }
                    SessionHudAction::OpenAiProvidersSettings => {
                        shell.open_ai_providers_settings(cx);
                    }
                    _ => {}
                }
            }
            if shell.handle_stage_pending_actions_tracked(cx) {
                shell_dirty = true;
            }
            shell.sync_active_bot_execution_hud_to_stage(cx);
            let insp_open = st.read(cx).is_inspector_open;
            shell.inspector.update(cx, |insp, insp_cx| {
                if !insp.floating_card_mode && insp.is_open != insp_open {
                    insp.is_open = insp_open;
                    insp_cx.notify();
                    shell_dirty = true;
                }
            });
            let stage_chrome_fp = {
                use std::collections::hash_map::DefaultHasher;
                use std::hash::{Hash, Hasher};
                let s = st.read(cx);
                let mut h = DefaultHasher::new();
                s.active_chat_id.hash(&mut h);
                s.chat_title.hash(&mut h);
                s.chat_subtitle.hash(&mut h);
                s.chat_avatar_initials.hash(&mut h);
                s.chat_avatar_url.hash(&mut h);
                s.active_fabushi_bot
                    .as_ref()
                    .map(|b| {
                        (
                            b.bot_user_id,
                            &b.display_name,
                            &b.avatar_shape,
                            &b.avatar_color,
                            &b.execution_state,
                        )
                    })
                    .hash(&mut h);
                s.peer_user_id.hash(&mut h);
                s.is_bot_chat.hash(&mut h);
                s.is_effective_group_chat().hash(&mut h);
                s.group_member_tiles.hash(&mut h);
                s.group_member_briefs.hash(&mut h);
                s.group_header_members.hash(&mut h);
                s.bot_activity_state.hash(&mut h);
                s.bot_activity_detail.hash(&mut h);
                s.active_thread_id.hash(&mut h);
                s.thread_tabs.hash(&mut h);
                s.active_model_label.hash(&mut h);
                s.active_thinking_effort.hash(&mut h);
                s.model_picker_open.hash(&mut h);
                s.pinned_popover_entries().len().hash(&mut h);
                s.pinned_popover_open.hash(&mut h);
                s.search_open.hash(&mut h);
                s.more_menu_open.hash(&mut h);
                s.is_inspector_open.hash(&mut h);
                s.is_bot_companion_open.hash(&mut h);
                s.effective_stage_width().to_bits().hash(&mut h);
                s.message_ttl_seconds.hash(&mut h);
                s.is_channel_isolated.hash(&mut h);
                s.is_archived_chat.hash(&mut h);
                s.provider_connected.hash(&mut h);
                s.pending_model_badge.hash(&mut h);
                s.reduced_motion.hash(&mut h);
                s.window_glass.hash(&mut h);
                s.thread_tab_menu_id.hash(&mut h);
                s.show_bot_start_bar.hash(&mut h);
                s.profile_popover_open.hash(&mut h);
                s.context_popover_open.hash(&mut h);
                s.execution_popover_open.hash(&mut h);
                s.context_usage
                    .as_ref()
                    .map(|u| (u.used_tokens, u.window_tokens, u.compacting))
                    .hash(&mut h);
                s.active_side_panel_width_px.to_bits().hash(&mut h);
                s.compact_floating_overlay.hash(&mut h);
                h.finish()
            };
            if prev_stage_chrome_fp != Some(stage_chrome_fp) {
                prev_stage_chrome_fp = Some(stage_chrome_fp);
                shell_dirty = true;
            }
            if shell_dirty {
                cx.notify();
            }
        })
        .detach();
        fn composer_shell_fingerprint(
            shell: &AppShell,
            comp: &Entity<crate::views::canonical_composer::CanonicalComposer>,
            cx: &gpui::App,
        ) -> (bool, u64) {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let mut h = DefaultHasher::new();
            let has_pending = {
                let c = comp.read(cx);
                let pending = c.submitted_message.is_some()
                    || c.submitted_attachment.is_some()
                    || c.pending_send_silent.is_some()
                    || c.pending_schedule_message.is_some()
                    || c.pending_edit_commit.is_some()
                    || c.pending_attached_files.is_some()
                    || c.pending_attached_caption.is_some()
                    || c.pending_send_sticker_emoji.is_some()
                    || c.pending_send_dice.is_some()
                    || c.pending_send_gif.is_some()
                    || c.pending_open_poll_modal
                    || c.pending_open_location_modal
                    || c.pending_open_contact_modal
                    || c.pending_inline_bot_fetch.is_some()
                    || c.pending_inline_bot_choose.is_some()
                    || c.pending_inline_bot_switch_pm.is_some()
                    || c.pending_launch_miniapp.is_some()
                    || c.pending_bot_keyboard_press.is_some()
                    || c.pending_openbot_add_action.is_some()
                    || c.pending_stop_active_turn
                    || c.pending_live_voice_start
                    || c.pending_toggle_model_picker
                    || c.pending_open_ai_providers_settings
                    || c.pending_toggle_context_popover
                    || c.pending_send_sticker_typed.is_some()
                    || c.pending_send_gif_typed.is_some()
                    || c.pending_open_todo_modal
                    || c.pending_refresh_stickers.is_some()
                    || c.pending_install_sticker_set.is_some()
                    || c.pending_open_create_sticker_set_modal
                    || c.pending_refresh_gifs.is_some()
                    || c.pending_open_upload_gif_modal
                    || c.pending_open_schedule_modal.is_some()
                    || c.pending_agent_mode_change.is_some()
                    || c.pending_direct_shell.is_some()
                    || matches!(
                        c.voice_gesture.state,
                        crate::views::composer::voice_gesture::VoiceGestureState::Completed { .. }
                            | crate::views::composer::voice_gesture::VoiceGestureState::Discarded
                    );
                let text = c.text();
                text.len().hash(&mut h);
                text.hash(&mut h);
                c.is_input_focused.hash(&mut h);
                c.is_compose_isolated.hash(&mut h);
                c.selected_send_as_peer_id.hash(&mut h);
                c.is_recording_voice().hash(&mut h);
                std::mem::discriminant(&c.voice_gesture.state).hash(&mut h);
                c.ime_machine.is_composing().hash(&mut h);
                c.ime_machine.preedit_text().hash(&mut h);
                c.editor.attachments.len().hash(&mut h);
                c.editor.send_options_open.hash(&mut h);
                c.attachments_drawer.is_open.hash(&mut h);
                c.is_emoji_picker_open.hash(&mut h);
                c.is_formatting_open.hash(&mut h);
                c.is_bot_keyboard_open.hash(&mut h);
                c.model_selector_visible.hash(&mut h);
                c.model_picker_open.hash(&mut h);
                c.context_popover_open.hash(&mut h);
                c.is_agent_busy.hash(&mut h);
                c.replying_to.as_ref().map(|(id, _, _)| *id).hash(&mut h);
                c.editing_message.as_ref().map(|(id, _)| *id).hash(&mut h);
                c.hermes_ac_visible.hash(&mut h);
                c.bot_ac_visible.hash(&mut h);
                c.dollar_ac_visible.hash(&mut h);
                c.context_ref_hint_open.hash(&mut h);
                c.inline_bot_query_active.is_some().hash(&mut h);
                std::mem::discriminant(&c.agent_mode).hash(&mut h);
                std::mem::discriminant(&c.prompt_mode).hash(&mut h);
                pending
            };
            shell.prev_composer_focused.get().hash(&mut h);
            shell.bot_browser.last_rendered_cdp_surface_focused.hash(&mut h);
            shell.is_chats_inline_unoccluded(cx).hash(&mut h);
            shell.should_hide_composer(cx).hash(&mut h);
            shell.is_compose_or_creation_modal_active(cx).hash(&mut h);
            shell.stage.read(cx).active_chat_id.hash(&mut h);
            (has_pending, h.finish())
        }
        let mut prev_composer_fp: Option<u64> = None;
        cx.observe(&self.composer, move |shell, comp, cx| {
            let (has_pending_action, cur_composer_fp) = composer_shell_fingerprint(shell, &comp, cx);
            if !has_pending_action && prev_composer_fp == Some(cur_composer_fp) {
                return;
            }
            let (att_opt, focused, launch_miniapp, kb_press, selected_send_as, comp_isolated, draft_text) =
                comp.update(cx, |c, _| {
                    (
                        c.submitted_attachment.take(),
                        c.is_input_focused,
                        c.take_launch_miniapp(),
                        c.take_bot_keyboard_press(),
                        c.selected_send_as_peer_id,
                        c.is_compose_isolated,
                        c.text().to_string(),
                    )
                });
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            shell.stage.update(cx, |st, _| {
                st.sync_direct_dm_input(&draft_text, now_ms);
            });
            let is_compose_or_modal = shell.is_compose_or_creation_modal_active(cx);
            let composer_focus_active = focused
                && shell.is_chats_inline_unoccluded(cx)
                && !shell.should_hide_composer(cx);
            let was_focused = shell.prev_composer_focused.get();
            let composer_rising_edge = !was_focused && composer_focus_active;
            let composer_falling_edge = was_focused && !composer_focus_active;
            shell.prev_composer_focused.set(composer_focus_active);
            if composer_rising_edge {
                crate::components::ui::notify_caret_activity();
                shell.sidebar.update(cx, |sb, scx| {
                    if sb.search_focused {
                        sb.search_focused = false;
                        scx.notify();
                    }
                });
                shell.stage.update(cx, |st, stcx| {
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
                shell.inspector.update(cx, |ins, icx| {
                    if ins.is_bot_input_active() {
                        ins.blur_bot_input();
                        icx.notify();
                    }
                });
                if shell.content_hub.read(cx).active_input
                    == ContentHubInputTarget::QuickDrawerSearch
                {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.blur_input();
                        hcx.notify();
                    });
                }
                shell.blur_side_terminals(cx);
                shell.clear_embedded_miniapp_focus_claims(cx);
                shell.floating_tabs.focused_cua_stream_window_id = None;
                shell.floating_tabs.focused_custom_tab_window_id = None;
                shell.bot_fusion.side_panel.new_tab_search_focused = false;
                shell.bot_fusion.side_panel.custom_tab_editor_focused = false;
                shell.bot_fusion.side_panel.browser_address_focused = false;
                shell.bot_fusion.side_panel.browser_page_menu_open = false;
                shell.clear_all_ime_preedits(cx);
            } else if composer_falling_edge && comp.read(cx).ime_machine.is_composing() {
                comp.update(cx, |c, ccx| {
                    c.ime_machine.on_ime_cancel();
                    c.sync_autocomplete();
                    ccx.notify();
                });
            }
            if !is_compose_or_modal && !comp_isolated {
                if let (Some(chat_id), Some(pid)) = (shell.stage.read(cx).active_chat_id, selected_send_as) {
                    if shell.session_sync.send_as_peers.chosen(chat_id) != Some(pid) {
                        shell.session_sync.send_as_peers.set_chosen(chat_id, pid);
                    }
                }
            }
            if let Some(kind) = att_opt {
                shell.append_outgoing_attachment(&kind, cx);
            }
            if let Some((bot_id, bot_un, short_name, url)) = launch_miniapp {
                shell.launch_miniapp_from_composer(bot_id, &bot_un, &short_name, &url, cx);
            }
            if let Some(btn) = kb_press {
                if !is_compose_or_modal && !comp_isolated {
                    let lang = shell.active_lang_id();
                    match btn.kind {
                        BotKeyboardButtonKind::WebApp(url) => {
                            if !shell.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
                                if crate::views::app_shell::shell_truth::is_safe_inline_external_url(&url)
                                    || gpui_telegram_proto::miniapp_contracts::parse_miniapp_uri(&url).is_some()
                                {
                                    shell.launch_miniapp_from_composer(0, "", "", &url, cx);
                                } else {
                                    shell.enqueue_localized_toast(
                                        "已阻止不安全的链接协议",
                                        "Blocked unsafe URL scheme",
                                        2200,
                                        cx,
                                    );
                                }
                            }
                        }
                        BotKeyboardButtonKind::Url(url) => {
                            if !shell.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
                                if !crate::views::app_shell::shell_truth::is_safe_inline_external_url(&url)
                                    && gpui_telegram_proto::miniapp_contracts::parse_miniapp_uri(&url).is_none()
                                {
                                    shell.enqueue_localized_toast(
                                        "已阻止不安全的链接协议",
                                        "Blocked unsafe URL scheme",
                                        2200,
                                        cx,
                                    );
                                } else {
                                    let chat_opt = shell.stage.read(cx).active_chat_id;
                                    if !shell.launch_miniapp_from_uri(
                                        &url,
                                        chat_opt,
                                        MiniAppLaunchMode::InlineKeyboard,
                                        cx,
                                    ) {
                                        shell.open_external_url_with_toast(&url, cx);
                                    }
                                }
                            }
                        }
                        BotKeyboardButtonKind::Callback(bytes) => {
                            let handled_apple = match std::str::from_utf8(&bytes) {
                                Ok(s) => shell.try_handle_or_swallow_apple_deep_link(s, true, cx),
                                Err(_) => crate::views::app_shell::shell_content_hub::is_apple_deep_link_candidate(
                                    &String::from_utf8_lossy(&bytes),
                                ),
                            };
                            if !handled_apple {
                                if let Ok(cb_data) = std::str::from_utf8(&bytes) {
                                    let trimmed = cb_data.trim().to_string();
                                    if !trimmed.is_empty() {
                                        if let Some(cid) = crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                            shell.stage.read(cx).active_chat_id,
                                            shell.sidebar.read(cx).active_chat_id,
                                        ) {
                                            let msg_id = shell
                                                .stage
                                                .read(cx)
                                                .messages
                                                .iter()
                                                .rev()
                                                .find(|m| !m.is_outgoing())
                                                .map(|m| m.id)
                                                .unwrap_or(0);
                                            shell.dispatch_real_bot_callback(cid, msg_id, trimmed, cx);
                                        }
                                    }
                                }
                            }
                        }
                        BotKeyboardButtonKind::SwitchInline { query, same_peer } => {
                            let active_chat = crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                shell.stage.read(cx).active_chat_id,
                                shell.sidebar.read(cx).active_chat_id,
                            );
                            let bot_uname = active_chat
                                .and_then(|cid| shell.session_sync.rich_chats_by_id.get(&cid))
                                .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                                .map(|s| s.trim().trim_start_matches('@').to_string())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "BotFather".to_string());
                            if same_peer {
                                let focus_composer = shell.can_focus_chat_composer(cx);
                                shell.composer.update(cx, |c, ccx| {
                                    c.prefill_inline_bot_query(&bot_uname, &query);
                                    c.is_input_focused = focus_composer;
                                    ccx.notify();
                                });
                            } else {
                                shell.open_modal_dialog(
                                    tr_str(lang, "选择对话", "Choose Chat"),
                                    ModalDialogKind::ChooseChatForInline {
                                        bot_username: bot_uname,
                                        query,
                                    },
                                    420.0,
                                    460.0,
                                    cx,
                                );
                            }
                        }
                        BotKeyboardButtonKind::RequestPhone => {
                            let active_chat =
                                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                            if !active_chat.is_some_and(|cid| {
                                shell.block_if_e2ee_plaintext_unsupported(
                                    cid,
                                    "端到端加密聊天暂不支持分享未加密联系人",
                                    "Unencrypted contact sharing is disabled in E2EE chats",
                                    cx,
                                )
                            }) {
                                shell.refresh_contacts(cx);
                                let own_name = shell
                                    .session_sync
                                    .username
                                    .clone()
                                    .unwrap_or_else(|| "Me".to_string());
                                let own_phone = shell
                                    .settings_router
                                    .read(cx)
                                    .settings_main
                                    .as_ref()
                                    .map(|m| m.read(cx).profile.phone.clone())
                                    .unwrap_or_default();
                                shell.open_modal_dialog(
                                    tr_str(lang, "分享联系方式", "Share Contact"),
                                    ModalDialogKind::ShareContact,
                                    420.0,
                                    440.0,
                                    cx,
                                );
                                shell.modal_container.update(cx, |m, mcx| {
                                    if !own_phone.trim().is_empty() {
                                        m.dialog.primary_input = own_phone;
                                    }
                                    if !own_name.trim().is_empty() {
                                        m.dialog.secondary_input = own_name;
                                    }
                                    mcx.notify();
                                });
                            }
                        }
                        BotKeyboardButtonKind::RequestLocation => {
                            let active_chat =
                                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                            if !active_chat.is_some_and(|cid| {
                                shell.block_if_e2ee_plaintext_unsupported(
                                    cid,
                                    "端到端加密聊天暂不支持发送未加密位置",
                                    "Unencrypted location sharing is disabled in E2EE chats",
                                    cx,
                                )
                            }) {
                                shell.open_modal_dialog(
                                    tr_str(lang, "发送位置", "Send Location"),
                                    ModalDialogKind::SendLocation,
                                    420.0,
                                    420.0,
                                    cx,
                                );
                            }
                        }
                        BotKeyboardButtonKind::RequestPoll => {
                            let active_chat =
                                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                            if !active_chat.is_some_and(|cid| {
                                shell.block_if_e2ee_plaintext_unsupported(
                                    cid,
                                    "端到端加密聊天暂不支持创建未加密投票",
                                    "Unencrypted polls are disabled in E2EE chats",
                                    cx,
                                )
                            }) {
                                shell.open_modal_dialog(
                                    tr_str(lang, "创建投票", "Create Poll"),
                                    ModalDialogKind::CreatePoll,
                                    440.0,
                                    540.0,
                                    cx,
                                );
                            }
                        }
                        BotKeyboardButtonKind::RequestPollKind(kind) => {
                            let active_chat =
                                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                            if !active_chat.is_some_and(|cid| {
                                shell.block_if_e2ee_plaintext_unsupported(
                                    cid,
                                    "端到端加密聊天暂不支持创建未加密投票",
                                    "Unencrypted polls are disabled in E2EE chats",
                                    cx,
                                )
                            }) {
                                let is_quiz = kind
                                    .as_deref()
                                    .is_some_and(|k| k.eq_ignore_ascii_case("quiz"));
                                shell.open_modal_dialog(
                                    tr_str(lang, "创建投票", "Create Poll"),
                                    ModalDialogKind::CreatePoll,
                                    440.0,
                                    540.0,
                                    cx,
                                );
                                if is_quiz {
                                    shell.modal_container.update(cx, |m, mcx| {
                                        m.dialog.poll_quiz_mode = true;
                                        mcx.notify();
                                    });
                                }
                            }
                        }
                        BotKeyboardButtonKind::RequestPeer {
                            request_id,
                            peer_type,
                            user_is_bot,
                            max_quantity,
                        } => {
                            let active_chat =
                                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                            if !active_chat.is_some_and(|cid| {
                                shell.block_if_e2ee_plaintext_unsupported(
                                    cid,
                                    "端到端加密聊天暂不支持共享未加密会话对象",
                                    "Unencrypted peer sharing is disabled in E2EE chats",
                                    cx,
                                )
                            }) {
                                let mut candidates: Vec<(u64, String, bool)> = shell
                                    .session_sync
                                    .contacts_list
                                    .iter()
                                    .map(|c| {
                                        let name = format!(
                                            "{} {}",
                                            c.first_name.trim(),
                                            c.last_name.as_deref().unwrap_or("").trim()
                                        )
                                        .trim()
                                        .to_string();
                                        (
                                            c.user_id,
                                            if name.is_empty() {
                                                c.username
                                                    .clone()
                                                    .unwrap_or_else(|| format!("User #{}", c.user_id))
                                            } else {
                                                name
                                            },
                                            false,
                                        )
                                    })
                                    .collect();
                                for (cid, rc) in &shell.session_sync.rich_chats_by_id {
                                    let pid = rc.peer_user_id.unwrap_or(*cid);
                                    if pid > 0 && !candidates.iter().any(|(id, _, _)| *id == pid) {
                                        candidates.push((pid, rc.title.clone(), rc.is_bot));
                                    }
                                }
                                shell.open_modal_dialog(
                                    tr_str(lang, "选择共享对象", "Choose Requested Peer"),
                                    ModalDialogKind::ChooseRequestedPeer {
                                        request_id,
                                        peer_type,
                                        user_is_bot,
                                        max_quantity,
                                        candidates,
                                    },
                                    420.0,
                                    460.0,
                                    cx,
                                );
                            }
                        }
                        BotKeyboardButtonKind::Buy => {
                            let balance_stars = shell
                                .settings_router
                                .read(cx)
                                .settings_credits
                                .as_ref()
                                .map(|c| c.read(cx).balance_stars)
                                .unwrap_or(0);
                            shell.open_modal_dialog(
                                tr_str(lang, "确认支付", "Confirm Payment"),
                                ModalDialogKind::SendCredits {
                                    invoice_title: btn.text,
                                    stars_amount: 10,
                                    balance_stars,
                                },
                                420.0,
                                340.0,
                                cx,
                            );
                        }
                        BotKeyboardButtonKind::Default => {
                            if !btn.text.trim().is_empty() {
                                shell.append_non_composer_outgoing_text(btn.text, cx);
                            }
                        }
                    }
                }
            }
            if !is_compose_or_modal && !comp_isolated {
                let (inline_fetch, inline_choose, inline_switch_pm) = comp.update(cx, |c, _| {
                    (
                        c.pending_inline_bot_fetch.take(),
                        c.pending_inline_bot_choose.take(),
                        c.pending_inline_bot_switch_pm.take(),
                    )
                });
                if let Some((bot, q, off)) = inline_fetch {
                    shell.handle_inline_bot_query_fetch(bot, q, off, cx);
                }
                if let Some((bot, qid, q, item)) = inline_choose {
                    shell.handle_inline_bot_result_choose(bot, qid, q, item, cx);
                }
                if let Some((bot, param)) = inline_switch_pm {
                    shell.handle_inline_bot_switch_pm(bot, param, cx);
                }
            }
            shell.handle_composer_pending_actions(cx);
            if !is_compose_or_modal && !comp_isolated {
                shell.handle_composer_draft_change(cx);
            }
            let (_, post_composer_fp) = composer_shell_fingerprint(shell, &comp, cx);
            prev_composer_fp = Some(post_composer_fp);
            cx.notify();
        })
        .detach();
        fn inspector_shell_fingerprint(
            shell: &AppShell,
            insp: &Entity<crate::views::context_inspector::ContextInspector>,
            cx: &gpui::App,
        ) -> (bool, u64) {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let mut h = DefaultHasher::new();
            let has_pending = {
                let i = insp.read(cx);
                let pending = i.pending_media_open.is_some()
                    || i.pending_action.is_some()
                    || i.pending_leave_chat
                    || i.pending_fapp_open_app_id.is_some()
                    || i.pending_fapp_widget_action.is_some()
                    || i.pending_openbot_action.is_some()
                    || i.pending_flushed_bot_patch.is_some()
                    || i.pending_add_member_user_id.is_some();
                i.is_open.hash(&mut h);
                i.floating_card_mode.hash(&mut h);
                i.embedded_in_side_panel.hash(&mut h);
                i.is_bot_input_active().hash(&mut h);
                std::mem::discriminant(&i.active_tab).hash(&mut h);
                std::mem::discriminant(&i.subpage).hash(&mut h);
                std::mem::discriminant(&i.bot_config_focus).hash(&mut h);
                i.is_add_member_search_active().hash(&mut h);
                i.profile.bot_id.hash(&mut h);
                i.openbot_subpage
                    .map(|s| std::mem::discriminant(&s))
                    .hash(&mut h);
                i.openbot_text_focus
                    .map(|f| std::mem::discriminant(&f))
                    .hash(&mut h);
                i.avatar_editor_open.hash(&mut h);
                i.bot_identity_editing.hash(&mut h);
                i.bot_profile_card_tab.hash(&mut h);
                i.selected_activity_topic_id.hash(&mut h);
                i.activity_filter.hash(&mut h);
                i.activity_filter_menu_open.hash(&mut h);
                i.activity_detail_menu_open.hash(&mut h);
                i.activity_show_all_topics.hash(&mut h);
                i.channel_picture_editor_open.hash(&mut h);
                i.floating_card_width_px.to_bits().hash(&mut h);
                i.floating_card_height_px.to_bits().hash(&mut h);
                i.floating_card_compact.hash(&mut h);
                i.floating_hero_avatar_hidden.hash(&mut h);
                i.channel_owner_user_id.hash(&mut h);
                i.selected_group_member_id.hash(&mut h);
                i.bot_busy_mode.hash(&mut h);
                i.bot_is_busy.hash(&mut h);
                pending
            };
            shell.is_chats_inline_unoccluded(cx).hash(&mut h);
            shell.stage.read(cx).is_inspector_open.hash(&mut h);
            (has_pending, h.finish())
        }
        let mut prev_inspector_fp: Option<u64> = None;
        let mut prev_bot_focus: Option<(
            InspectorTab,
            InspectorSubpage,
            BotConfigFocusField,
            bool,
            u64,
        )> = None;
        cx.observe(&self.inspector, move |shell, insp, cx| {
            let (has_pending_action, cur_inspector_fp) =
                inspector_shell_fingerprint(shell, &insp, cx);
            if !has_pending_action && prev_inspector_fp == Some(cur_inspector_fp) {
                return;
            }
            let (
                is_open,
                cur_bot_focus,
                media_open,
                action,
                leave_chat,
                fapp_open_id,
                fapp_widget_action,
            ) = insp.update(cx, |i, _| {
                let focus = i.is_bot_input_active().then_some((
                    i.active_tab,
                    i.subpage,
                    i.bot_config_focus,
                    i.is_add_member_search_active(),
                    i.profile.bot_id,
                ));
                (
                    i.is_open && !i.floating_card_mode,
                    focus,
                    i.pending_media_open.take(),
                    i.take_action(),
                    i.take_pending_leave_chat(),
                    i.take_pending_fapp_open_app_id(),
                    i.take_pending_fapp_widget_action(),
                )
            });
            if let Some(app_id) = fapp_open_id {
                let _ = shell.launch_installed_fapp_offline(&app_id, cx);
            }
            if let Some((app_id, action_id)) = fapp_widget_action {
                shell.handle_fapp_manage_action(
                    crate::components::bots::fapp_host_ui::FappManageAction::TriggerInspectorAction {
                        app_id,
                        action_id,
                    },
                    cx,
                );
            }
            let chats_unoccluded = shell.is_chats_inline_unoccluded(cx);
            let prev_bot_active = prev_bot_focus.is_some();
            let cur_bot_active = cur_bot_focus.is_some();
            let bot_input_opening = !prev_bot_active && cur_bot_active;
            let bot_input_switched =
                prev_bot_active && cur_bot_active && cur_bot_focus != prev_bot_focus;
            if chats_unoccluded && bot_input_opening {
                if shell.content_hub.read(cx).active_input
                    == ContentHubInputTarget::QuickDrawerSearch
                {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.blur_input();
                        hcx.notify();
                    });
                }
                shell.clear_all_ime_preedits(cx);
            } else if chats_unoccluded && bot_input_switched {
                shell.clear_all_ime_preedits(cx);
            } else if chats_unoccluded
                && prev_bot_active
                && !cur_bot_active
                && !other_input_owns_ime(shell, cx)
            {
                shell.clear_all_ime_preedits(cx);
            }
            if chats_unoccluded && bot_input_opening {
                shell.blur_composer_and_cancel_ime(cx);
                shell.sidebar.update(cx, |sb, scx| {
                    if sb.search_focused {
                        sb.search_focused = false;
                        scx.notify();
                    }
                });
                shell.stage.update(cx, |st, stcx| {
                    let mut changed = false;
                    if st.active_bot_card_field.is_some() {
                        st.blur_bot_card_input();
                        changed = true;
                    }
                    if st.search_open {
                        st.search_open = false;
                        changed = true;
                    }
                    if changed {
                        stcx.notify();
                    }
                });
            }
            prev_bot_focus = cur_bot_focus;
            let skip_dup_media_open = matches!(
                (&media_open, &action),
                (
                    Some((u1, v1)),
                    Some(InspectorAction::OpenMedia { url: u2, is_video: v2 })
                ) if u1 == u2 && v1 == v2
            );
            if let Some((url, is_video)) = media_open {
                if !skip_dup_media_open {
                    let chat_no_forwards = shell.stage.read(cx).no_forwards;
                    shell.show_media_viewer_with_no_forwards(url, is_video, chat_no_forwards, cx);
                }
            }
            if let Some(act) = action {
                shell.handle_inspector_action(act, cx);
            }
            if leave_chat {
                shell.open_leave_or_delete_chat_modal(cx);
            }
            shell
                .stage
                .update(cx, |st, _| st.is_inspector_open = is_open);
            let (_, post_inspector_fp) = inspector_shell_fingerprint(shell, &insp, cx);
            prev_inspector_fp = Some(post_inspector_fp);
            cx.notify();
        })
        .detach();
    }

    /// Dispatches events emitted by `AuthWizardView` (authentication, close, server URL updates, theme/locale toggles, toasts).
    pub fn handle_auth_wizard_event(&mut self, ev: &AuthWizardEvent, cx: &mut Context<Self>) {
        match ev {
            AuthWizardEvent::Authenticated(auth) => {
                let vault_bootstrap = self
                    .auth_wizard
                    .update(cx, |w, _| w.take_pending_vault_bootstrap());
                if self.is_authenticated {
                    drop(vault_bootstrap);
                    self.close_login_modal(cx);
                    return;
                }
                self.close_login_modal(cx);
                self.apply_authenticated_session_with_vault(auth.clone(), vault_bootstrap, cx);
                self.enqueue_localized_non_chat_toast(
                    "已登录 Fabushi 账号",
                    "Signed in to Fabushi",
                    2200,
                    cx,
                );
            }
            AuthWizardEvent::CloseRequested => {
                self.close_login_modal(cx);
            }
            AuthWizardEvent::ServerUrlApplied(url) => {
                let was_modal_open = self.overlays.login_modal_open;
                let saved_modal_title = self.overlays.login_modal_title.clone();
                let saved_modal_subtitle = self.overlays.login_modal_subtitle.clone();
                self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
                let wizard_client = self.auth_wizard.read(cx).client.clone();
                let reuse_wizard_client = !Arc::ptr_eq(&wizard_client, &self.client)
                    && wizard_client.config.server_url == *url
                    && wizard_client.local_store.cache_dir().is_none();
                self.teardown_active_account_state(true, cx);
                let next_client = if reuse_wizard_client {
                    wizard_client
                } else {
                    let mut new_cfg = self.client.config.clone();
                    new_cfg.server_url = url.clone();
                    Arc::new(TelegramClient::new(new_cfg))
                };
                next_client
                    .ws_transport
                    .set_max_reconnect_attempts(next_client.config.max_reconnect_attempts);
                self.client = next_client;
                if let Some(ref handler) = self.remote_host.ipc_handler {
                    handler.set_client(self.client.clone());
                    handler.set_local_node_id(None);
                }
                let client_for_wizard = self.client.clone();
                self.auth_wizard.update(cx, |w, wcx| {
                    w.sync_client_for_server_url(client_for_wizard, url.clone());
                    if was_modal_open {
                        if !reuse_wizard_client {
                            w.prepare_for_modal_open(
                                saved_modal_title.clone(),
                                saved_modal_subtitle.clone(),
                                wcx,
                            );
                        }
                    } else {
                        w.on_modal_closed(wcx);
                    }
                });
                if was_modal_open {
                    self.overlays.login_modal_open = true;
                    self.overlays.login_modal_title = saved_modal_title;
                    self.overlays.login_modal_subtitle = saved_modal_subtitle;
                }
                self.reset_conversation_views(url, None, cx);
                self.spawn_ws_status_observer(cx);
                self.sync_settings_advanced_to_active_proxy(cx);
                cx.notify();
            }
            AuthWizardEvent::Toast {
                message,
                duration_ms,
            } => {
                self.show_non_chat_toast(message.clone(), *duration_ms, cx);
            }
            AuthWizardEvent::ToggleTheme => {
                let next = toggle_desktop_theme_mode(self.theme_state.theme_mode);
                self.apply_theme_selection(next, None, None, cx);
                self.sync_auth_wizard_visuals(cx);
            }
            AuthWizardEvent::ToggleLanguage => {
                self.toggle_language_pref(cx);
                self.sync_auth_wizard_visuals(cx);
            }
        }
    }

    fn toggle_language_pref(&mut self, cx: &mut Context<Self>) {
        let next = toggled_language_code(&self.preferences.localization.language_code).to_string();
        self.update_preferences(cx, |p| p.localization.language_code = next);
    }

    /// Dispatches high-level actions and preference mutations emitted by `SettingsRouter`.
    pub fn handle_settings_router_event(
        &mut self,
        ev: &SettingsRouterEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SettingsRouterEvent::CloseRequested => {
                self.stop_settings_mic_test_capture(cx);
                self.close_settings(cx);
            }
            SettingsRouterEvent::OpenLoginModal { reason } => {
                self.open_login_modal(reason.clone(), None, cx);
            }
            SettingsRouterEvent::LogoutRequested => {
                self.stop_settings_mic_test_capture(cx);
                self.logout(cx);
            }
            SettingsRouterEvent::LockAppNow => {
                self.stop_settings_mic_test_capture(cx);
                self.lock_app_now(cx);
            }
            SettingsRouterEvent::CopyClipboard(txt) => {
                cx.write_to_clipboard(ClipboardItem::new_string(txt.clone()));
                self.enqueue_localized_non_chat_toast(
                    "已复制到剪贴板",
                    "Copied to clipboard",
                    1800,
                    cx,
                );
            }
            SettingsRouterEvent::UpdateInterfaceScale(pct) => {
                let pct = *pct;
                self.update_preferences(cx, |p| p.interface_scale_pct = pct);
            }
            SettingsRouterEvent::UpdateKeepAwakeWhenLocked(enabled) => {
                let enabled = *enabled;
                self.update_preferences(cx, |p| p.keep_awake_when_locked = enabled);
            }
            SettingsRouterEvent::OpenModal {
                title,
                kind,
                width,
                height,
            } => {
                if let ModalDialogKind::EditPrivacy { category } = kind {
                    let exc_key =
                        crate::views::app_shell::shell_settings_sync::privacy_category_to_exc_key(
                            category,
                        );
                    let (rule_str, allow_ids, deny_ids) = self
                        .settings_router
                        .read(cx)
                        .settings_privacy
                        .as_ref()
                        .map(|sp| {
                            let s = sp.read(cx);
                            let val = match exc_key {
                                "phone_privacy" => s.phone_privacy.clone(),
                                "phone_discovery_privacy" => s.phone_discovery_privacy.clone(),
                                "last_seen_privacy" => s.last_seen_privacy.clone(),
                                "photo_privacy" => s.photo_privacy.clone(),
                                "calls_privacy" => s.calls_privacy.clone(),
                                "p2p_calls_privacy" => s.p2p_calls_privacy.clone(),
                                "forwards_privacy" => s.forwards_privacy.clone(),
                                "voice_messages_privacy" => s.voice_messages_privacy.clone(),
                                "bio_privacy" => s.bio_privacy.clone(),
                                "birthday_privacy" => s.birthday_privacy.clone(),
                                "gifts_privacy" => s.gifts_privacy.clone(),
                                "saved_music_privacy" => s.saved_music_privacy.clone(),
                                "messages_privacy" => s.messages_privacy.clone(),
                                _ => s.groups_privacy.clone(),
                            };
                            let (a, d) = s
                                .privacy_exceptions
                                .get(exc_key)
                                .map(|ex| (ex.allow_user_ids.clone(), ex.deny_user_ids.clone()))
                                .unwrap_or_default();
                            (val, a, d)
                        })
                        .unwrap_or_else(|| ("Contacts".to_string(), Vec::new(), Vec::new()));
                    let rule_opt = match rule_str.trim().to_ascii_lowercase().as_str() {
                        "everybody" | "everyone" | "all" => {
                            crate::views::boxes::edit_privacy_box::PrivacyRuleOption::Everyone
                        }
                        "nobody" | "none" => {
                            crate::views::boxes::edit_privacy_box::PrivacyRuleOption::Nobody
                        }
                        "premium" => {
                            crate::views::boxes::edit_privacy_box::PrivacyRuleOption::Premium
                        }
                        _ => crate::views::boxes::edit_privacy_box::PrivacyRuleOption::Contacts,
                    };
                    self.open_modal_dialog(title.clone(), kind.clone(), *width, *height, cx);
                    self.modal_container.update(cx, |m, mcx| {
                        m.dialog.selected_privacy_rule = rule_opt;
                        m.dialog.privacy_allow_user_ids = allow_ids;
                        m.dialog.privacy_deny_user_ids = deny_ids;
                        mcx.notify();
                    });
                } else {
                    self.open_modal_dialog(title.clone(), kind.clone(), *width, *height, cx);
                }
            }
            SettingsRouterEvent::ApplyTheme {
                mode,
                accent,
                wallpaper,
            } => self.apply_theme_selection(*mode, Some(*accent), Some(wallpaper.clone()), cx),
            SettingsRouterEvent::UpdateChatPrefs {
                font_size,
                bubble_radius,
                send_on_enter,
                suggest_stickers,
                loop_animated_stickers,
                blur_wallpaper,
            } => {
                self.theme_state.bubble_radius_px = *bubble_radius;
                self.composer.update(cx, |c, ccx| {
                    c.send_on_enter = *send_on_enter;
                    c.suggest_stickers_by_emoji = *suggest_stickers;
                    c.loop_animated_stickers = *loop_animated_stickers;
                    c.stickers_list.loop_animated = *loop_animated_stickers;
                    ccx.notify();
                });
                self.stage.update(cx, |st, stcx| {
                    st.loop_animated_stickers = *loop_animated_stickers;
                    stcx.notify();
                });
                self.update_preferences(cx, |p| {
                    p.appearance.font_size = *font_size;
                    p.appearance.bubble_radius = *bubble_radius;
                    p.appearance.send_on_enter = *send_on_enter;
                    p.appearance.suggest_stickers_by_emoji = *suggest_stickers;
                    p.appearance.loop_animated_stickers = *loop_animated_stickers;
                    p.appearance.blur_wallpaper = *blur_wallpaper;
                });
            }
            SettingsRouterEvent::SaveProfile {
                first_name,
                last_name,
                username,
                phone,
                bio,
            } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可编辑个人资料",
                    "Sign in to edit your profile",
                    cx,
                ) {
                    return;
                }
                let req = ProtoUpdateProfileRequest {
                    first_name: Some(first_name.clone()),
                    last_name: Some(last_name.clone()),
                    username: username.clone(),
                    phone: Some(phone.clone()),
                    bio: Some(bio.clone()),
                    avatar_media_id: self.session_sync.my_avatar_media_id.clone(),
                    emoji_status: None,
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .update_profile_with_token(&fence.token, fence.client_epoch, &req)
                            .await
                    },
                    |s, res, cx| match res {
                        Ok(_) => {
                            let msg = tr_str(s.active_lang_id(), "个人资料已保存", "Profile saved")
                                .to_string();
                            let info = s
                                .settings_router
                                .update(cx, |r, rcx| r.ensure_information(rcx));
                            info.update(cx, |is, icx| {
                                is.status_message = Some(msg.clone());
                                icx.notify();
                            });
                            s.show_non_chat_toast(msg, 2200, cx);
                            s.refresh_settings_truth(cx);
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Save failed: {e}"), 2600, cx);
                            cx.notify();
                        }
                    },
                );
            }
            SettingsRouterEvent::UploadProfileAvatar => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可上传个人头像",
                    "Sign in to upload a profile photo",
                    cx,
                ) {
                    return;
                }
                let prompt_title = tr_str(
                    self.active_lang_id(),
                    "选择个人头像照片",
                    "Choose Profile Photo",
                );
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(gpui::SharedString::from(prompt_title)),
                });
                let info_ent = self
                    .settings_router
                    .update(cx, |r, rcx| r.ensure_information(rcx));
                let (first_name, last_name, username, phone, bio) =
                    info_ent.read_with(cx, |si, _| {
                        (
                            si.first_name.clone(),
                            si.last_name.clone(),
                            (!si.username.trim().is_empty()).then(|| si.username.clone()),
                            si.phone.clone(),
                            si.bio.clone(),
                        )
                    });
                let Some(fence) = self.capture_client_fence() else {
                    return;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let Ok(Ok(Some(paths))) = rx.await else {
                        return;
                    };
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let Ok(bytes) = std::fs::read(&path) else {
                        let _ = weak.update(app, |s, cx| {
                            s.show_non_chat_toast(
                                tr_str(
                                    s.active_lang_id(),
                                    "无法读取所选头像文件",
                                    "Unable to read selected image file",
                                )
                                .to_string(),
                                2600,
                                cx,
                            );
                        });
                        return;
                    };
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let ext = path
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("png")
                        .to_ascii_lowercase();
                    let mime = match ext.as_str() {
                        "jpg" | "jpeg" => "image/jpeg",
                        "webp" => "image/webp",
                        _ => "image/png",
                    }
                    .to_string();
                    let fname = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("avatar.png")
                        .to_string();
                    let local_path_str = path.display().to_string();
                    let local_path_buf = path.clone();
                    let res = async {
                        let up = fence
                            .client
                            .upload_media_with_token(
                                &fence.token,
                                fence.client_epoch,
                                &fname,
                                &mime,
                                bytes,
                            )
                            .await?;
                        let file_id = up.file_id;
                        let req = ProtoUpdateProfileRequest {
                            first_name: (!first_name.trim().is_empty()).then_some(first_name),
                            last_name: Some(last_name),
                            username,
                            phone: (!phone.trim().is_empty()).then_some(phone),
                            bio: Some(bio),
                            avatar_media_id: Some(file_id.clone()),
                            emoji_status: None,
                        };
                        let profile = fence
                            .client
                            .update_profile_with_token(&fence.token, fence.client_epoch, &req)
                            .await?;
                        Ok::<_, gpui_telegram_client::HttpClientError>((file_id, profile))
                    }
                    .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        match res {
                            Ok((file_id, _)) => {
                                crate::views::stage::rich_meta::register_local_media_path(
                                    &file_id,
                                    local_path_buf,
                                );
                                s.session_sync.my_avatar_media_id = Some(file_id.clone());
                                let info = s
                                    .settings_router
                                    .update(cx, |r, rcx| r.ensure_information(rcx));
                                info.update(cx, |si, sicx| {
                                    si.sync_avatar(Some(file_id), Some(local_path_str));
                                    si.status_message = Some(
                                        tr_str(
                                            s.active_lang_id(),
                                            "头像已更新",
                                            "Profile photo updated",
                                        )
                                        .to_string(),
                                    );
                                    sicx.notify();
                                });
                                s.show_non_chat_toast(
                                    tr_str(
                                        s.active_lang_id(),
                                        "个人头像已上传",
                                        "Profile photo updated",
                                    )
                                    .to_string(),
                                    2200,
                                    cx,
                                );
                                s.refresh_my_avatar_across_groups(cx);
                                s.refresh_settings_truth(cx);
                            }
                            Err(e) => {
                                s.show_non_chat_toast(
                                    format!("Avatar upload failed: {e}"),
                                    2800,
                                    cx,
                                );
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsRouterEvent::OpenProfileQrCard => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可生成个人二维码名片",
                    "Sign in to view your profile QR card",
                    cx,
                ) {
                    return;
                }
                let info_ent = self
                    .settings_router
                    .update(cx, |r, rcx| r.ensure_information(rcx));
                let (display_name, username) = info_ent.read_with(cx, |si, _| {
                    let full = format!("{} {}", si.first_name, si.last_name)
                        .trim()
                        .to_string();
                    (
                        if full.is_empty() {
                            si.username.clone()
                        } else {
                            full
                        },
                        si.username.trim().trim_start_matches('@').to_string(),
                    )
                });
                let base_url = self.client.http_client.base_url.trim_end_matches('/');
                let uid = self.session_sync.user_id.unwrap_or(0);
                let link_url = if !username.is_empty() {
                    format!("{base_url}/{username}")
                } else {
                    format!("{base_url}/u/{uid}")
                };
                let subtitle = if !username.is_empty() {
                    format!("@{username}")
                } else {
                    format!("ID #{uid}")
                };
                self.open_modal_dialog(
                    tr_str(self.active_lang_id(), "二维码名片", "QR Card"),
                    ModalDialogKind::QrCard {
                        title: if display_name.is_empty() {
                            format!("User #{uid}")
                        } else {
                            display_name
                        },
                        subtitle,
                        link_url,
                    },
                    380.0,
                    440.0,
                    cx,
                );
            }
            SettingsRouterEvent::TwoFactorMutation(pw_opt) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理两步验证云密码",
                    "Sign in to manage Two-Step Verification",
                    cx,
                ) {
                    return;
                }
                let pw_opt = pw_opt.clone();
                let enabled = pw_opt.is_some();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        match pw_opt {
                            Some(pw) => fence
                                .client
                                .set_2fa_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    &TwoFactorSetRequest {
                                        current_password: None,
                                        new_password: pw,
                                        hint: None,
                                        recovery_email: None,
                                    },
                                )
                                .await
                                .is_ok(),
                            None => fence
                                .client
                                .disable_2fa_with_token(&fence.token, fence.client_epoch, None)
                                .await
                                .is_ok(),
                        }
                    },
                    move |s, ok, cx| {
                        if !ok {
                            s.enqueue_localized_non_chat_toast(
                                "两步验证操作失败",
                                "Failed to update 2FA",
                                2400,
                                cx,
                            );
                            return;
                        }
                        let pe = s.settings_router.update(cx, |r, rcx| r.ensure_privacy(rcx));
                        pe.update(cx, |ps, pcx| {
                            ps.set_two_factor_enabled(enabled);
                            pcx.notify();
                        });
                        let (zh, en) = if enabled {
                            ("两步验证密码已启用", "Two-Step Verification enabled")
                        } else {
                            ("两步验证已关闭", "Two-Step Verification disabled")
                        };
                        s.enqueue_localized_non_chat_toast(zh, en, 2200, cx);
                    },
                );
            }
            SettingsRouterEvent::PushUserSettings => self.push_user_settings_to_backend(cx),
            SettingsRouterEvent::RevokeSession(sid) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理活跃设备会话",
                    "Sign in to manage active sessions",
                    cx,
                ) {
                    return;
                }
                let sid = sid.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let _ = fence
                            .client
                            .revoke_session_with_token(&fence.token, fence.client_epoch, &sid)
                            .await;
                    },
                    |s, _, cx| {
                        s.enqueue_localized_non_chat_toast(
                            "已注销该设备会话",
                            "Session terminated",
                            2000,
                            cx,
                        );
                        s.refresh_settings_truth(cx);
                    },
                );
            }
            SettingsRouterEvent::RevokeOtherSessions => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理活跃设备会话",
                    "Sign in to manage active sessions",
                    cx,
                ) {
                    return;
                }
                self.spawn_authed_shell_fut(
                    cx,
                    |fence| async move {
                        let _ = fence
                            .client
                            .revoke_other_sessions_with_token(&fence.token, fence.client_epoch)
                            .await;
                    },
                    |s, _, cx| {
                        s.enqueue_localized_non_chat_toast(
                            "已注销所有其他设备",
                            "Terminated all other sessions",
                            2200,
                            cx,
                        );
                        s.refresh_settings_truth(cx);
                    },
                );
            }
            SettingsRouterEvent::ApproveQrPairing(token) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可批准新设备扫码登录",
                    "Sign in to approve device QR pairing",
                    cx,
                ) {
                    return;
                }
                let tok = token.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .qr_pair_accept_with_token(&fence.token, fence.client_epoch, &tok)
                            .await
                    },
                    |s, res, cx| {
                        let sas = s
                            .settings_router
                            .update(cx, |r, rcx| r.ensure_active_sessions(rcx));
                        match res {
                            Ok(()) => {
                                sas.update(cx, |sec, scx| {
                                    sec.qr_pair_input.clear();
                                    sec.qr_pair_input_focused = false;
                                    sec.qr_pair_status_message = Some(
                                        tr_str(
                                            &sec.language_id,
                                            "新设备配对登录已批准！",
                                            "New device pairing approved!",
                                        )
                                        .to_string(),
                                    );
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "已批准新设备配对登录",
                                    "Approved new device QR login",
                                    2400,
                                    cx,
                                );
                                s.refresh_settings_truth(cx);
                            }
                            Err(err) => {
                                sas.update(cx, |sec, scx| {
                                    sec.qr_pair_status_message =
                                        Some(format!("Pairing failed: {err}"));
                                    scx.notify();
                                });
                                s.show_non_chat_toast(
                                    format!("QR approval failed: {err}"),
                                    2600,
                                    cx,
                                );
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::UnblockPeer { user_id, .. } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理屏蔽名单",
                    "Sign in to manage blocked users",
                    cx,
                ) {
                    return;
                }
                let uid = *user_id;
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let _ = fence
                            .client
                            .unblock_user_with_token(&fence.token, fence.client_epoch, uid)
                            .await;
                    },
                    |s, _, cx| {
                        s.enqueue_localized_non_chat_toast(
                            "已取消屏蔽该用户",
                            "User unblocked",
                            2000,
                            cx,
                        );
                        s.refresh_chats(cx);
                    },
                );
            }
            SettingsRouterEvent::UpdateLocalPasscode {
                disable,
                hash,
                auto_lock_seconds,
            } => {
                if *disable {
                    self.overlays.is_passcode_locked = false;
                    self.overlays.passcode_unlock_input.clear();
                    self.overlays.passcode_unlock_error = None;
                    self.update_preferences(cx, |p| p.local_passcode_hash = None);
                    self.push_user_settings_to_backend(cx);
                    self.enqueue_localized_non_chat_toast(
                        "本地密码锁已关闭",
                        "Local passcode disabled",
                        2000,
                        cx,
                    );
                } else {
                    self.update_preferences(cx, |p| {
                        p.local_passcode_hash = hash.clone();
                        p.auto_lock_seconds = u64::from(*auto_lock_seconds);
                    });
                }
            }
            SettingsRouterEvent::UpdateGlobalTtl(_) => {
                self.push_user_settings_to_backend(cx);
                cx.notify();
            }
            SettingsRouterEvent::ApplyGlobalTtlToExistingChats(ttl) => {
                let ttl_secs = *ttl;
                let direct_chat_ids: Vec<u64> = {
                    let sb = self.sidebar.read(cx);
                    let saved_id = sb.saved_messages_id;
                    sb.dialogs
                        .iter()
                        .filter(|d| {
                            Some(d.id) != saved_id
                                && d.folder != "Groups"
                                && d.folder != "Channels"
                                && !self.session_sync.rich_chats_by_id.get(&d.id).is_some_and(
                                    |rc| {
                                        rc.is_group
                                            || rc.is_channel
                                            || matches!(rc.chat_type, 1 | 2 | 3 | 5)
                                            || rc.kind.as_deref() == Some("saved")
                                    },
                                )
                        })
                        .map(|d| d.id)
                        .collect()
                };
                for &cid in &direct_chat_ids {
                    if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                        rc.message_ttl_seconds = ttl_secs;
                    }
                }
                let active_cid = self.stage.read(cx).active_chat_id;
                if active_cid.is_some_and(|cid| direct_chat_ids.contains(&cid)) {
                    self.stage.update(cx, |st, st_cx| {
                        st.message_ttl_seconds = ttl_secs;
                        st_cx.notify();
                    });
                }
                if let Some(fence) = self.capture_client_fence() {
                    let ids = direct_chat_ids.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        for cid in ids {
                            if !fence.preflight_ui(&weak, app).await {
                                break;
                            }
                            let _ = fence
                                .client
                                .set_chat_ttl_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                    ttl_secs,
                                )
                                .await;
                        }
                    })
                    .detach();
                }
                let msg = if self.active_lang_id().starts_with("zh") {
                    format!(
                        "已将自动删除规则应用到 {} 个私聊会话",
                        direct_chat_ids.len()
                    )
                } else {
                    format!(
                        "Applied auto-delete timer to {} private chats",
                        direct_chat_ids.len()
                    )
                };
                self.show_non_chat_toast(msg, 2200, cx);
                cx.notify();
            }
            SettingsRouterEvent::UpdateNotificationPrefs {
                private_chats,
                groups,
                channels,
                sound_enabled,
                flash_taskbar,
                include_muted_in_badge,
                badge_count_messages,
            } => {
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_notification_badge_rules(*badge_count_messages, *include_muted_in_badge);
                    sb_cx.notify();
                });
                self.update_preferences(cx, |p| {
                    p.notifications.private_chats = *private_chats;
                    p.notifications.groups = *groups;
                    p.notifications.channels = *channels;
                    p.notifications.sound_enabled = *sound_enabled;
                    p.notifications.flash_taskbar = *flash_taskbar;
                    p.notifications.include_muted_in_badge = *include_muted_in_badge;
                    p.notifications.badge_count_messages = *badge_count_messages;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::UpdateNotificationReactionsPrefs {
                notify_reactions,
                notify_stories,
                contacts_only,
                sound_enabled,
            } => {
                self.update_preferences(cx, |p| {
                    p.notifications.reaction_notifications = *notify_reactions;
                    p.notifications.story_reaction_notifications = *notify_stories;
                    p.notifications.reaction_contacts_only = *contacts_only;
                    p.notifications.reaction_sound_enabled = *sound_enabled;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::UpdateNotificationTypePrefs {
                alerts_enabled,
                preview_enabled,
                sound_enabled,
            } => {
                self.update_preferences(cx, |p| {
                    p.notifications.type_alerts_enabled = *alerts_enabled;
                    p.notifications.type_preview_enabled = *preview_enabled;
                    p.notifications.type_sound_enabled = *sound_enabled;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::UpdateFolderTags(on) => {
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.folder_tags_enabled = *on;
                    sb_cx.notify();
                });
                self.update_preferences(cx, |p| p.folder_tags_enabled = *on);
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::CreateFolder { id, title } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理云端对话分组",
                    "Sign in to manage cloud chat folders",
                    cx,
                ) {
                    return;
                }
                let dto = ChatFolderDto {
                    id: *id as i64,
                    title: title.clone(),
                    include_contacts: true,
                    include_non_contacts: true,
                    include_groups: true,
                    include_channels: true,
                    include_bots: true,
                    ..Default::default()
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let _ = fence
                            .client
                            .save_folder_with_token(&fence.token, fence.client_epoch, &dto)
                            .await;
                    },
                    |s, _, cx| s.refresh_folders(cx),
                );
            }
            SettingsRouterEvent::UpdateFolder(dto) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理云端对话分组",
                    "Sign in to manage cloud chat folders",
                    cx,
                ) {
                    return;
                }
                let dto_owned = dto.clone();
                let fid = dto_owned.id;
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .update_folder_with_token(
                                &fence.token,
                                fence.client_epoch,
                                fid,
                                &dto_owned,
                            )
                            .await
                    },
                    |s, res, cx| match res {
                        Ok(_) => {
                            s.enqueue_localized_non_chat_toast(
                                "分组规则已保存",
                                "Folder filters saved",
                                1800,
                                cx,
                            );
                            s.refresh_folders(cx);
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Update folder failed: {e}"), 2400, cx)
                        }
                    },
                );
            }
            SettingsRouterEvent::ReorderFolders(dtos) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理云端对话分组",
                    "Sign in to manage cloud chat folders",
                    cx,
                ) {
                    return;
                }
                let dtos_owned = dtos.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        for dto in dtos_owned {
                            let _ = fence
                                .client
                                .update_folder_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    dto.id,
                                    &dto,
                                )
                                .await;
                        }
                    },
                    |s, _, cx| s.refresh_folders(cx),
                );
            }
            SettingsRouterEvent::DeleteFolder(fid) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理云端对话分组",
                    "Sign in to manage cloud chat folders",
                    cx,
                ) {
                    return;
                }
                let fid = *fid as i64;
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let _ = fence
                            .client
                            .delete_folder_with_token(&fence.token, fence.client_epoch, fid)
                            .await;
                    },
                    |s, _, cx| s.refresh_folders(cx),
                );
            }
            SettingsRouterEvent::RefreshFolderLinks(fid) => {
                let fid = *fid;
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .list_folder_links_with_token(&fence.token, fence.client_epoch, fid)
                            .await
                    },
                    move |s, res, cx| {
                        if let Ok(links) = res {
                            s.settings_router.update(cx, |sr, scx| {
                                let sf = sr.ensure_folders(scx);
                                sf.update(scx, |sf, sf_cx| {
                                    sf.sync_folder_links(fid, links);
                                    sf_cx.notify();
                                });
                            });
                        }
                    },
                );
            }
            SettingsRouterEvent::CreateFolderLink(fid) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可生成分组分享链接",
                    "Sign in to create folder share links",
                    cx,
                ) {
                    return;
                }
                let fid = *fid;
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let created = fence
                            .client
                            .create_folder_link_with_token(
                                &fence.token,
                                fence.client_epoch,
                                fid,
                                None,
                                None,
                            )
                            .await?;
                        let list = fence
                            .client
                            .list_folder_links_with_token(&fence.token, fence.client_epoch, fid)
                            .await
                            .unwrap_or_else(|_| vec![created.clone()]);
                        Ok::<_, gpui_telegram_client::HttpClientError>((created, list))
                    },
                    move |s, res, cx| match res {
                        Ok((created, links)) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(created.url.clone()));
                            s.settings_router.update(cx, |sr, scx| {
                                let sf = sr.ensure_folders(scx);
                                sf.update(scx, |sf, sf_cx| {
                                    sf.sync_folder_links(fid, links);
                                    sf_cx.notify();
                                });
                            });
                            s.enqueue_localized_non_chat_toast(
                                "已生成并复制分组分享链接",
                                "Folder share link created and copied",
                                2200,
                                cx,
                            );
                        }
                        Err(e) => s.show_non_chat_toast(
                            format!("Create folder link failed: {e}"),
                            2400,
                            cx,
                        ),
                    },
                );
            }
            SettingsRouterEvent::DeleteFolderLink { folder_id, slug } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理分组分享链接",
                    "Sign in to manage folder share links",
                    cx,
                ) {
                    return;
                }
                let fid = *folder_id;
                let slug = slug.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .delete_folder_link_with_token(
                                &fence.token,
                                fence.client_epoch,
                                fid,
                                &slug,
                            )
                            .await?;
                        fence
                            .client
                            .list_folder_links_with_token(&fence.token, fence.client_epoch, fid)
                            .await
                    },
                    move |s, res, cx| {
                        if let Ok(links) = res {
                            s.settings_router.update(cx, |sr, scx| {
                                let sf = sr.ensure_folders(scx);
                                sf.update(scx, |sf, sf_cx| {
                                    sf.sync_folder_links(fid, links);
                                    sf_cx.notify();
                                });
                            });
                            s.enqueue_localized_non_chat_toast(
                                "已撤销分组分享链接",
                                "Folder share link revoked",
                                2000,
                                cx,
                            );
                        }
                    },
                );
            }
            SettingsRouterEvent::ImportFolderLink(slug) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可导入分组分享链接",
                    "Sign in to import a chat folder link",
                    cx,
                ) {
                    return;
                }
                let slug = slug.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .import_folder_link_with_token(&fence.token, fence.client_epoch, &slug)
                            .await
                    },
                    |s, res, cx| match res {
                        Ok(folder) => {
                            let msg = if s.active_lang_id().starts_with("zh") {
                                format!("已导入分组「{}」", folder.title)
                            } else {
                                format!("Imported folder \"{}\"", folder.title)
                            };
                            s.show_non_chat_toast(msg, 2200, cx);
                            s.refresh_folders(cx);
                            s.refresh_chats(cx);
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Import folder failed: {e}"), 2600, cx)
                        }
                    },
                );
            }
            SettingsRouterEvent::UpdateAdvancedPrefs {
                ask_download_path,
                opengl_enabled,
                native_window_frame,
                tray_icon_enabled,
                auto_update_enabled,
                keep_awake_when_locked,
            } => {
                self.update_preferences(cx, |p| {
                    p.ask_download_path = *ask_download_path;
                    p.opengl_enabled = *opengl_enabled;
                    p.native_window_frame = *native_window_frame;
                    p.tray_icon_enabled = *tray_icon_enabled;
                    p.auto_update_enabled = *auto_update_enabled;
                    p.keep_awake_when_locked = *keep_awake_when_locked;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::PickDownloadPath => {
                let prompt_title = tr_str(
                    self.active_lang_id(),
                    "选择默认下载目录",
                    "Choose Default Download Folder",
                );
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(gpui::SharedString::from(prompt_title)),
                });
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if let Ok(Ok(Some(paths))) = rx.await {
                        if let Some(dir) = paths.into_iter().next() {
                            let path_str = dir.display().to_string();
                            let _ = weak.update(app, |shell, cx| {
                                shell.update_preferences(cx, |p| {
                                    p.download_path = Some(path_str.clone());
                                });
                                shell.settings_router.update(cx, |sr, scx| {
                                    let sa = sr.ensure_advanced(scx);
                                    sa.update(scx, |sa, sa_cx| {
                                        sa.download_path = path_str.clone();
                                        sa_cx.notify();
                                    });
                                });
                                shell.push_user_settings_to_backend(cx);
                                shell.enqueue_localized_non_chat_toast(
                                    "默认下载目录已更新",
                                    "Default download folder updated",
                                    2000,
                                    cx,
                                );
                            });
                        }
                    }
                })
                .detach();
            }
            SettingsRouterEvent::OpenExportDataModal => {
                let active_chat = crate::views::app_shell::resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                );
                if active_chat.is_some_and(|cid| self.is_chat_no_forwards(cid, cx)) {
                    let lang = self.active_lang_id();
                    self.show_toast(
                        tr_str(
                            lang,
                            "此会话禁止导出和转发内容",
                            "Chat export is disabled for content-protected chats",
                        ),
                        2600,
                        cx,
                    );
                } else {
                    let label = tr_str(self.active_lang_id(), "导出聊天数据", "Export Chat Data");
                    let title = self.stage.read(cx).chat_title.clone();
                    self.open_modal_dialog(
                        label,
                        ModalDialogKind::ExportData { chat_title: title },
                        420.0,
                        360.0,
                        cx,
                    );
                }
            }
            SettingsRouterEvent::UpdateLocalStoragePrefs {
                max_cache_gb,
                retention_weeks,
            } => {
                self.update_preferences(cx, |p| {
                    p.max_cache_gb = u64::from(*max_cache_gb);
                    p.retention_weeks = *retention_weeks;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::UpdateAutoDownloadPrefs {
                photos,
                videos,
                files,
                max_file_size_mb,
            } => {
                self.update_preferences(cx, |p| {
                    p.auto_download.photos = *photos;
                    p.auto_download.videos = *videos;
                    p.auto_download.files = *files;
                    p.auto_download.max_file_size_mb = *max_file_size_mb;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::ClearLocalCache => self.clear_local_cache_files(cx),
            SettingsRouterEvent::UpdateCallPrefs {
                input_device,
                output_device,
                camera_device,
            } => self.update_preferences(cx, |p| {
                p.audio_input_device = input_device.clone();
                p.audio_output_device = output_device.clone();
                p.camera_device = camera_device.clone();
            }),
            SettingsRouterEvent::ToggleMicTest(active) => {
                self.overlays.mic_test_loop_gen = self.overlays.mic_test_loop_gen.wrapping_add(1);
                let expected_gen = self.overlays.mic_test_loop_gen;
                if *active {
                    let mut start_ok = true;
                    if self.rtc_talk.active_call_id.is_none()
                        && self.rtc_talk.talk_mode_overlay.is_none()
                        && !self.rtc_talk.voice_recorder.is_recording()
                    {
                        start_ok = self.rtc_talk.voice_recorder.start().is_ok();
                    }
                    if !start_ok && !self.rtc_talk.voice_recorder.is_recording() {
                        self.enqueue_localized_non_chat_toast(
                            "当前环境未检测到可用麦克风输入流",
                            "Microphone capture unavailable in current environment",
                            2200,
                            cx,
                        );
                    }
                    cx.spawn(
                        async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                            loop {
                                app.background_executor()
                                    .timer(std::time::Duration::from_millis(80))
                                    .await;
                                let keep = weak_shell
                                    .update(app, |shell, cx| {
                                        if shell.overlays.mic_test_loop_gen != expected_gen {
                                            return false;
                                        }
                                        let raw = shell.rtc_talk.voice_recorder.current_level();
                                        let norm = (f32::from(raw) / 8192.0).clamp(0.0, 1.0);
                                        let mut still_testing = false;
                                        shell.settings_router.update(cx, |sr, scx| {
                                            if let Some(ref sc) = sr.settings_calls {
                                                sc.update(scx, |sc, sc_cx| {
                                                    still_testing = sc.mic_test_active;
                                                    if still_testing {
                                                        sc.set_mic_level_normalized(norm);
                                                        sc_cx.notify();
                                                    }
                                                });
                                            }
                                        });
                                        still_testing
                                    })
                                    .unwrap_or(false);
                                if !keep {
                                    break;
                                }
                            }
                        },
                    )
                    .detach();
                } else {
                    self.stop_settings_mic_test_capture(cx);
                }
                cx.notify();
            }
            SettingsRouterEvent::UpdatePowerSavingPrefs {
                enabled,
                threshold_pct,
                animate_stickers_chat,
                animate_stickers_panel,
                animate_emoji_panel,
                autoplay_gifs,
                autoplay_videos,
            } => {
                self.update_preferences(cx, |p| {
                    p.power_saving_enabled = *enabled;
                    p.power_saving_threshold_pct = *threshold_pct;
                    p.animate_stickers_chat = *animate_stickers_chat;
                    p.animate_stickers_panel = *animate_stickers_panel;
                    p.animate_emoji_panel = *animate_emoji_panel;
                    p.autoplay_gifs = *autoplay_gifs;
                    p.autoplay_videos = *autoplay_videos;
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::TopupStars(amount) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可充值额度",
                    "Sign in to top up credits",
                    cx,
                ) {
                    return;
                }
                let amount = i64::from(*amount);
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .wallet_topup_with_token(&fence.token, fence.client_epoch, amount)
                            .await
                    },
                    |s, res, cx| {
                        match res {
                            Ok(_) => s.enqueue_localized_non_chat_toast(
                                "额度充值已到账",
                                "Credits top-up completed",
                                2200,
                                cx,
                            ),
                            Err(e) => {
                                let pfx =
                                    tr_str(s.active_lang_id(), "额度充值失败", "Top-up failed");
                                s.show_non_chat_toast(format!("{pfx}: {e}"), 2600, cx);
                                cx.notify();
                            }
                        }
                        s.refresh_live_billing_center(cx);
                        s.refresh_wallet(cx);
                    },
                );
            }
            SettingsRouterEvent::WithdrawStars => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可申请创作者提现",
                    "Sign in to request creator payout",
                    cx,
                ) {
                    return;
                }
                self.spawn_authed_shell_fut(
                    cx,
                    |fence| async move {
                        fence
                            .client
                            .wallet_withdraw_with_token(
                                &fence.token,
                                fence.client_epoch,
                                None,
                                None,
                            )
                            .await
                    },
                    |s, res, cx| {
                        match res {
                            Ok(_) => s.enqueue_localized_non_chat_toast(
                                "创作者收益提现已提交",
                                "Creator payout submitted",
                                2400,
                                cx,
                            ),
                            Err(e) => {
                                let pfx =
                                    tr_str(s.active_lang_id(), "提现失败", "Withdrawal failed");
                                s.show_non_chat_toast(format!("{pfx}: {e}"), 2800, cx);
                            }
                        }
                        s.refresh_live_billing_center(cx);
                        s.refresh_wallet(cx);
                    },
                );
            }
            SettingsRouterEvent::ActivatePremium(months) => {
                let months = *months;
                if !self.require_auth_or_prompt_login(
                    "登录后即可订阅 Fabushi 方案",
                    "Sign in to subscribe to a Fabushi plan",
                    cx,
                ) {
                    return;
                }
                let (plan_id, rail, seat_count, currency, duration_days) =
                    self.settings_router.update(cx, |sr, scx| {
                        let sb = sr.ensure_billing(scx);
                        let b = sb.read(scx);
                        let chosen_plan = match b.selected_plan {
                            BillingPlanId::Free => match months {
                                12 => BillingPlanId::GoTeam,
                                6 => BillingPlanId::GoPlus,
                                _ => BillingPlanId::Go,
                            },
                            other => other,
                        };
                        (
                            chosen_plan,
                            b.selected_rail,
                            (chosen_plan == BillingPlanId::GoTeam)
                                .then_some(b.team_seat_count.max(2)),
                            b.currency.clone(),
                            b.selected_duration.duration_days(),
                        )
                    });
                let checkout_req = CheckoutRequest {
                    plan_id: Some(plan_id),
                    amount_usd_micros: None,
                    seat_count,
                    rail,
                    currency: Some(currency),
                    success_url: None,
                    cancel_url: None,
                    idempotency_key: Some(format!("sub-{}", uuid::Uuid::new_v4())),
                    duration_days,
                };
                self.open_billing_center(BillingCenterTab::Plans, cx);
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let billing = BillingClient::new(fence.client.http_client.clone())
                            .with_token(fence.token.clone());
                        let order_res = billing.checkout_subscription(&checkout_req).await;
                        let summary_opt = billing.get_summary().await.ok();
                        (order_res, summary_opt)
                    },
                    move |s, (order_res, summary_opt), cx| {
                        if let Some(summary) = summary_opt {
                            let is_paid = summary.plan_tier.is_go_plan();
                            let credit_micros = summary.credit_balance_micros;
                            let extra_enabled = summary.extra_usage_enabled;
                            s.settings_router.update(cx, |sr, scx| {
                                let sb = sr.ensure_billing(scx);
                                sb.update(scx, |b, bcx| {
                                    b.apply_summary(summary.clone());
                                    bcx.notify();
                                });
                                if let Some(sprem) = sr.settings_premium.clone() {
                                    sprem.update(scx, |p, pcx| {
                                        p.sync_billing_summary(summary.clone());
                                        pcx.notify();
                                    });
                                }
                                if let Some(scred) = sr.settings_credits.clone() {
                                    scred.update(scx, |c, ccx| {
                                        c.sync_billing_summary(summary.clone());
                                        ccx.notify();
                                    });
                                }
                                if let Some(sm) = sr.settings_main.clone() {
                                    sm.update(scx, |m, mcx| {
                                        m.profile.is_premium = is_paid;
                                        mcx.notify();
                                    });
                                }
                                if let Some(si) = sr.settings_information.clone() {
                                    si.update(scx, |info, icx| {
                                        info.is_premium = is_paid;
                                        icx.notify();
                                    });
                                }
                            });
                            s.sync_live_billing_summary_to_shell(
                                is_paid,
                                credit_micros,
                                extra_enabled,
                                cx,
                            );
                        }
                        match order_res {
                            Ok(order) => {
                                let has_qr = order
                                    .qr_code_url
                                    .as_deref()
                                    .is_some_and(|u| !u.trim().is_empty());
                                let mut opened_browser = false;
                                if has_qr {
                                    let order_clone = order.clone();
                                    s.settings_router.update(cx, |sr, scx| {
                                        let sb = sr.ensure_billing(scx);
                                        sb.update(scx, |b, bcx| {
                                            b.activate_qr_checkout_and_poll(order_clone, bcx);
                                        });
                                    });
                                } else if let Some(raw_url) = order.checkout_url.as_deref() {
                                    let trimmed = raw_url.trim();
                                    let lower = trimmed.to_ascii_lowercase();
                                    if (lower.starts_with("http://") || lower.starts_with("https://"))
                                        && !cfg!(test)
                                        && let Ok(validated) = crate::views::app_shell::provider_reauth::validate_external_browser_url(trimmed)
                                    {
                                        opened_browser = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&validated).is_ok();
                                    }
                                    let oid = order.order_id.clone();
                                    s.settings_router.update(cx, |sr, scx| {
                                        let sb = sr.ensure_billing(scx);
                                        sb.update(scx, |b, _| {
                                            b.pending_external_checkout_order_id = Some(oid);
                                        });
                                    });
                                }
                                let is_zh = s.active_lang_id().starts_with("zh");
                                let msg = if opened_browser {
                                    if is_zh {
                                        format!(
                                            "已创建订阅订单 {}（{}），请在浏览器中完成支付",
                                            order.order_id, order.rail
                                        )
                                    } else {
                                        format!(
                                            "Subscription order {} ({}) opened in browser — complete checkout to activate",
                                            order.order_id, order.rail
                                        )
                                    }
                                } else if is_zh {
                                    format!(
                                        "已创建订阅订单 {}（{}），请完成支付后刷新订阅状态",
                                        order.order_id, order.rail
                                    )
                                } else {
                                    format!(
                                        "Subscription order {} ({}) created — complete checkout to activate",
                                        order.order_id, order.rail
                                    )
                                };
                                s.show_non_chat_toast(msg, 3800, cx);
                                cx.notify();
                            }
                            Err(err) => {
                                let pfx = tr_str(
                                    s.active_lang_id(),
                                    "订阅结算暂不可用",
                                    "Subscription checkout unavailable",
                                );
                                s.show_non_chat_toast(format!("{pfx}: {err}"), 3400, cx);
                                cx.notify();
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::OpenUsageDialog => {
                self.open_live_usage_dialog(cx);
            }
            SettingsRouterEvent::BillingSummaryUpdated {
                is_paid,
                credit_balance_micros,
                extra_usage_enabled,
            } => {
                self.sync_live_billing_summary_to_shell(
                    *is_paid,
                    *credit_balance_micros,
                    *extra_usage_enabled,
                    cx,
                );
            }
            SettingsRouterEvent::RegisterPasskey(req) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可绑定通行密钥",
                    "Sign in to register a passkey",
                    cx,
                ) {
                    let spk = self.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_registering = false;
                        scx.notify();
                    });
                    return;
                }
                let app_root = self.app_root_dir.clone();
                let server_url = self.client.config.server_url.clone();
                let user_id = self.session_sync.user_id.unwrap_or(0);
                let username = self.session_sync.username.clone().unwrap_or_default();
                let dev_name = req.device_name.clone();
                let mode = req.protection_mode;
                let pin_opt = req.pin.clone();
                let is_zh = self.active_lang_id().starts_with("zh");
                let prompt_reason = if is_zh {
                    format!("验证身份以创建 Fabushi 通行密钥「{}」", dev_name)
                } else {
                    format!(
                        "Verify your identity to create Fabushi Passkey \"{}\"",
                        dev_name
                    )
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        if mode.requires_os_auth() {
                            match crate::platform::mac::webauthn_mac::verify_os_device_owner(
                                &prompt_reason,
                                false,
                            )
                            .await
                            {
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Verified => {}
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Cancelled => {
                                    drop(pin_opt);
                                    return Err(gpui_telegram_client::HttpClientError::Api {
                                        status: 499,
                                        message: if is_zh {
                                            "已取消系统身份验证，通行密钥未创建".to_string()
                                        } else {
                                            "System identity verification cancelled — passkey not created"
                                                .to_string()
                                        },
                                    });
                                }
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Unavailable(
                                    msg,
                                )
                                | crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Failed(
                                    msg,
                                ) => {
                                    drop(pin_opt);
                                    return Err(gpui_telegram_client::HttpClientError::Api {
                                        status: 403,
                                        message: if is_zh {
                                            format!("系统身份验证未通过：{msg}")
                                        } else {
                                            format!("System identity verification failed: {msg}")
                                        },
                                    });
                                }
                            }
                        }

                        let app_root_bg = app_root.clone();
                        let server_url_bg = server_url.clone();
                        let username_bg = username.clone();
                        let dev_name_bg = dev_name.clone();
                        let (rec, body) = fence
                            .client
                            .runtime()
                            .spawn_blocking(move || {
                                let res = crate::views::auth::local_passkey_store::generate_and_store_protected_p256_credential(
                                    &app_root_bg,
                                    &server_url_bg,
                                    user_id,
                                    &username_bg,
                                    &dev_name_bg,
                                    mode,
                                    pin_opt.as_deref().map(String::as_str),
                                );
                                drop(pin_opt);
                                res
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Passkey keygen task failed: {e}")))
                            .map_err(|msg| gpui_telegram_client::HttpClientError::Api {
                                status: 400,
                                message: msg,
                            })?;

                        if let Err(err) = fence
                            .client
                            .register_passkey_with_token(&fence.token, fence.client_epoch, &body)
                            .await
                        {
                            let _ = crate::views::auth::local_passkey_store::remove_local_credential(
                                &app_root,
                                &rec.credential_id,
                            );
                            return Err(err);
                        }
                        fence
                            .client
                            .list_passkeys_with_token(&fence.token, fence.client_epoch)
                            .await
                    },
                    |s, res, cx| {
                        let spk = s.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                        match res {
                            Ok(rows) => {
                                s.sync_passkey_rows_to_settings(&rows, cx);
                                spk.update(cx, |sec, scx| {
                                    sec.close_create_form();
                                    sec.set_status(
                                        tr_str(
                                            &sec.language_id,
                                            "通行密钥已加密保存于本机并绑定到当前账号",
                                            "Passkey encrypted on this device and bound to your account",
                                        ),
                                        false,
                                    );
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "通行密钥创建成功",
                                    "Passkey created",
                                    2400,
                                    cx,
                                );
                            }
                            Err(err) => {
                                let msg = match &err {
                                    gpui_telegram_client::HttpClientError::Api { message, .. } => {
                                        message.clone()
                                    }
                                    other => other.to_string(),
                                };
                                spk.update(cx, |sec, scx| {
                                    sec.is_registering = false;
                                    sec.set_status(msg.clone(), true);
                                    scx.notify();
                                });
                                s.show_non_chat_toast(msg, 2800, cx);
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::RenamePasskey {
                credential_id,
                new_name,
            } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理通行密钥",
                    "Sign in to manage passkeys",
                    cx,
                ) {
                    let spk = self.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_busy = false;
                        scx.notify();
                    });
                    return;
                }
                let cid = credential_id.clone();
                let name = new_name.clone();
                let app_root = self.app_root_dir.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .rename_passkey_with_token(&fence.token, fence.client_epoch, &cid, &name)
                            .await?;
                        let _ = crate::views::auth::local_passkey_store::rename_local_credential(
                            &app_root, &cid, &name,
                        );
                        fence
                            .client
                            .list_passkeys_with_token(&fence.token, fence.client_epoch)
                            .await
                    },
                    |s, res, cx| {
                        let spk = s.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                        match res {
                            Ok(rows) => {
                                s.sync_passkey_rows_to_settings(&rows, cx);
                                spk.update(cx, |sec, scx| {
                                    sec.set_status(
                                        tr_str(
                                            &sec.language_id,
                                            "通行密钥名称已更新",
                                            "Passkey renamed",
                                        ),
                                        false,
                                    );
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "通行密钥名称已更新",
                                    "Passkey renamed",
                                    2000,
                                    cx,
                                );
                            }
                            Err(err) => {
                                spk.update(cx, |sec, scx| {
                                    sec.is_busy = false;
                                    sec.set_status(format!("Rename failed: {err}"), true);
                                    scx.notify();
                                });
                                s.show_non_chat_toast(
                                    format!("Rename passkey failed: {err}"),
                                    2600,
                                    cx,
                                );
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::UpgradePasskeyProtection(req) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可升级通行密钥保护",
                    "Sign in to upgrade passkey protection",
                    cx,
                ) {
                    let spk = self.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_busy = false;
                        scx.notify();
                    });
                    return;
                }
                let app_root = self.app_root_dir.clone();
                let cid = req.credential_id.clone();
                let target_mode = req.target_mode;
                let pin_opt = req.pin.clone();
                let is_zh = self.active_lang_id().starts_with("zh");
                let prompt_reason = if is_zh {
                    "验证身份以将旧版通行密钥升级为加密保护".to_string()
                } else {
                    "Verify your identity to upgrade legacy passkey encryption".to_string()
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let mut os_verified = false;
                        if target_mode.requires_os_auth() {
                            match crate::platform::mac::webauthn_mac::verify_os_device_owner(
                                &prompt_reason,
                                false,
                            )
                            .await
                            {
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Verified => {
                                    os_verified = true;
                                }
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Cancelled => {
                                    drop(pin_opt);
                                    return Err(gpui_telegram_client::HttpClientError::Api {
                                        status: 499,
                                        message: if is_zh {
                                            "已取消系统身份验证，保护模式未更改".to_string()
                                        } else {
                                            "System verification cancelled — key unchanged".to_string()
                                        },
                                    });
                                }
                                crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Unavailable(
                                    msg,
                                )
                                | crate::platform::mac::webauthn_mac::OsLocalAuthOutcome::Failed(
                                    msg,
                                ) => {
                                    drop(pin_opt);
                                    return Err(gpui_telegram_client::HttpClientError::Api {
                                        status: 403,
                                        message: msg,
                                    });
                                }
                            }
                        }
                        fence
                            .client
                            .runtime()
                            .spawn_blocking(move || {
                                let r = crate::views::auth::local_passkey_store::upgrade_legacy_credential_protection(
                                    &app_root,
                                    &cid,
                                    target_mode,
                                    os_verified,
                                    pin_opt.as_deref().map(String::as_str),
                                );
                                drop(pin_opt);
                                r
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Upgrade task failed: {e}")))
                            .map_err(|msg| gpui_telegram_client::HttpClientError::Api {
                                status: 400,
                                message: msg,
                            })?;
                        fence
                            .client
                            .list_passkeys_with_token(&fence.token, fence.client_epoch)
                            .await
                    },
                    |s, res, cx| {
                        let spk = s.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                        match res {
                            Ok(rows) => {
                                s.sync_passkey_rows_to_settings(&rows, cx);
                                spk.update(cx, |sec, scx| {
                                    sec.set_status(
                                        tr_str(
                                            &sec.language_id,
                                            "旧版通行密钥已升级为加密保护",
                                            "Legacy passkey upgraded to encrypted protection",
                                        ),
                                        false,
                                    );
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "通行密钥保护已升级",
                                    "Passkey protection upgraded",
                                    2200,
                                    cx,
                                );
                            }
                            Err(err) => {
                                let msg = match &err {
                                    gpui_telegram_client::HttpClientError::Api { message, .. } => {
                                        message.clone()
                                    }
                                    other => other.to_string(),
                                };
                                spk.update(cx, |sec, scx| {
                                    sec.is_busy = false;
                                    sec.set_status(msg.clone(), true);
                                    scx.notify();
                                });
                                s.show_non_chat_toast(msg, 2800, cx);
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::DeletePasskey(credential_id) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理通行密钥",
                    "Sign in to manage passkeys",
                    cx,
                ) {
                    let spk = self.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_busy = false;
                        scx.notify();
                    });
                    return;
                }
                let cid = credential_id.clone();
                let app_root = self.app_root_dir.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        fence
                            .client
                            .delete_passkey_with_token(&fence.token, fence.client_epoch, &cid)
                            .await?;
                        let _ = crate::views::auth::local_passkey_store::remove_local_credential(
                            &app_root, &cid,
                        );
                        fence
                            .client
                            .list_passkeys_with_token(&fence.token, fence.client_epoch)
                            .await
                    },
                    |s, res, cx| {
                        let spk = s
                            .settings_router
                            .update(cx, |r, rcx| r.ensure_passkeys(rcx));
                        match res {
                            Ok(rows) => {
                                s.sync_passkey_rows_to_settings(&rows, cx);
                                spk.update(cx, |sec, scx| {
                                    sec.set_status(
                                        tr_str(
                                            &sec.language_id,
                                            "通行密钥已从服务器与本机移除",
                                            "Passkey removed from server and this device",
                                        ),
                                        false,
                                    );
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "已移除通行密钥",
                                    "Passkey deleted",
                                    2000,
                                    cx,
                                );
                            }
                            Err(err) => {
                                spk.update(cx, |sec, scx| {
                                    sec.is_busy = false;
                                    sec.set_status(format!("Delete failed: {err}"), true);
                                    scx.notify();
                                });
                                s.show_non_chat_toast(
                                    format!("Delete passkey failed: {err}"),
                                    2600,
                                    cx,
                                );
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::CleanupOrphanLocalPasskeys => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可清理本机残留通行密钥",
                    "Sign in to clean up stale local passkeys",
                    cx,
                ) {
                    let spk = self.settings_router.update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_busy = false;
                        scx.notify();
                    });
                    return;
                }
                let app_root = self.app_root_dir.clone();
                let server_url = self.client.config.server_url.clone();
                let current_uid = self.session_sync.user_id.unwrap_or(0);
                self.spawn_authed_shell_fut(
                    cx,
                    move |fence| async move {
                        let rows = fence
                            .client
                            .list_passkeys_with_token(&fence.token, fence.client_epoch)
                            .await?;
                        let server_cids: std::collections::HashSet<String> = rows
                            .iter()
                            .filter_map(|r| {
                                r.get("credential_id")
                                    .or_else(|| r.get("id"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                            })
                            .collect();
                        let locals =
                            crate::views::auth::local_passkey_store::list_local_credentials_for_server(
                                &app_root,
                                &server_url,
                            );
                        let mut removed = 0usize;
                        for rec in locals {
                            if (current_uid == 0 || rec.user_id == current_uid)
                                && !server_cids.contains(&rec.credential_id)
                            {
                                if crate::views::auth::local_passkey_store::remove_local_credential(
                                    &app_root,
                                    &rec.credential_id,
                                )
                                .unwrap_or(false)
                                {
                                    removed += 1;
                                }
                            }
                        }
                        Ok::<_, gpui_telegram_client::HttpClientError>((rows, removed))
                    },
                    |s, res, cx| {
                        let spk = s
                            .settings_router
                            .update(cx, |r, rcx| r.ensure_passkeys(rcx));
                        match res {
                            Ok((rows, removed)) => {
                                s.sync_passkey_rows_to_settings(&rows, cx);
                                spk.update(cx, |sec, scx| {
                                    let msg = if sec.is_zh() {
                                        format!("已清理 {} 个本机失效通行密钥", removed)
                                    } else {
                                        format!("Cleaned up {} stale local passkey(s)", removed)
                                    };
                                    sec.set_status(msg, false);
                                    scx.notify();
                                });
                                s.enqueue_localized_non_chat_toast(
                                    "已清理本机失效通行密钥",
                                    "Cleaned up stale local passkeys",
                                    2000,
                                    cx,
                                );
                            }
                            Err(err) => {
                                spk.update(cx, |sec, scx| {
                                    sec.is_busy = false;
                                    let msg = if sec.is_zh() {
                                        format!("清理本机残留密钥失败：{err}")
                                    } else {
                                        format!("Failed to clean up local passkeys: {err}")
                                    };
                                    sec.set_status(msg, true);
                                    scx.notify();
                                });
                            }
                        }
                    },
                );
            }
            SettingsRouterEvent::RefreshPasskeys => {
                self.refresh_passkeys_truth(cx);
            }
            SettingsRouterEvent::UpdatePasskeysPrefs(names) => {
                self.update_preferences(cx, |p| p.passkey_names = names.clone());
                self.enqueue_localized_non_chat_toast(
                    "通行密钥设置已保存",
                    "Passkeys updated",
                    1800,
                    cx,
                );
            }
            SettingsRouterEvent::UpdateWebsitesPrefs(domains) => {
                self.update_preferences(cx, |p| p.connected_website_domains = domains.clone());
                self.push_user_settings_to_backend(cx);
                self.enqueue_localized_non_chat_toast(
                    "已更新授权网站列表",
                    "Connected websites updated",
                    1800,
                    cx,
                );
            }
            SettingsRouterEvent::UpdateShortcutsPrefs { enabled, filter } => {
                self.update_preferences(cx, |p| {
                    p.shortcuts_enabled = *enabled;
                    p.shortcuts_filter = filter.clone();
                });
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::UpdateBusinessPrefs(tools) => {
                self.update_preferences(cx, |p| p.business_configured_tools = tools.clone());
                self.push_user_settings_to_backend(cx);
            }
            SettingsRouterEvent::SelectLanguage(code) => {
                self.update_preferences(cx, |p| p.localization.language_code = code.to_string())
            }
            SettingsRouterEvent::ToggleLanguage => self.toggle_language_pref(cx),
            SettingsRouterEvent::Computers(ev) => self.handle_computer_settings_event(ev, cx),
            SettingsRouterEvent::AiProviders(ev) => self.handle_ai_providers_settings_event(ev, cx),
            SettingsRouterEvent::Browser(ev) => self.handle_browser_settings_event(ev, cx),
            SettingsRouterEvent::VaultCustody(act) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理云端保险库与密钥同步",
                    "Sign in to manage Cloud Vault & key sync",
                    cx,
                ) {
                    return;
                }
                self.handle_settings_vault_action(act, cx);
            }
            SettingsRouterEvent::ActiveInputFieldChanged => {
                if self.is_settings_unoccluded(cx) {
                    self.clear_all_ime_preedits(cx);
                }
            }
            SettingsRouterEvent::Navigated(sec) => {
                if self.is_settings_unoccluded(cx) {
                    self.clear_all_ime_preedits(cx);
                } else {
                    self.settings_router
                        .update(cx, |sr, scx| sr.clear_all_preedits(scx));
                }
                if *sec != SettingsSectionType::Calls {
                    self.stop_settings_mic_test_capture(cx);
                }
                if *sec == SettingsSectionType::Computers {
                    self.refresh_computers(cx);
                    self.refresh_remote_assist_and_grants(cx);
                    self.sync_computers_to_views(cx);
                } else if *sec == SettingsSectionType::AiProviders {
                    self.refresh_magpie_state(cx);
                    self.probe_provider_runtimes_and_sync(cx);
                    self.refresh_live_integrations_catalog(cx);
                } else if *sec == SettingsSectionType::Browser {
                    self.refresh_browser_settings_async(cx);
                } else if *sec == SettingsSectionType::PrivacySecurity {
                    self.settings_router.update(cx, |r, rcx| {
                        let _ = r.ensure_privacy(rcx);
                    });
                    self.sync_vault_custody_to_settings(cx);
                    self.refresh_pending_device_sync_requests(cx);
                    self.refresh_passkeys_truth(cx);
                } else if *sec == SettingsSectionType::Passkeys {
                    self.settings_router.update(cx, |r, rcx| {
                        let _ = r.ensure_passkeys(rcx);
                    });
                    self.refresh_passkeys_truth(cx);
                } else if *sec == SettingsSectionType::Plugins {
                    self.sync_settings_plugins_snapshot(cx);
                } else if matches!(
                    *sec,
                    SettingsSectionType::Billing
                        | SettingsSectionType::Premium
                        | SettingsSectionType::Credits
                ) {
                    self.refresh_live_billing_center(cx);
                }
                cx.notify();
            }
            SettingsRouterEvent::Plugins(ev) => match ev {
                SettingsPluginsEvent::BrowseDirectory { tab } => {
                    let nav_tab = match tab {
                        SettingsPluginsTab::Plugins => MarketplaceNavTab::Plugins,
                        SettingsPluginsTab::Apps => MarketplaceNavTab::Apps,
                        SettingsPluginsTab::Assistants => MarketplaceNavTab::Agents,
                        SettingsPluginsTab::Mcp => MarketplaceNavTab::Plugins,
                        SettingsPluginsTab::Skills => MarketplaceNavTab::Skills,
                    };
                    self.open_marketplace_tab(nav_tab, cx);
                }
                SettingsPluginsEvent::ImportPluginArchive => {
                    self.pick_and_inspect_plugin_archive(cx);
                }
                SettingsPluginsEvent::AddCustomMcp => {
                    self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
                    self.content_hub.update(cx, |hub, hcx| {
                        hub.marketplace.custom_form.reset_new();
                        hub.marketplace.push_route(MarketplaceRoute::CustomServerForm {
                            edit_server_id: None,
                        });
                        hcx.notify();
                    });
                }
                SettingsPluginsEvent::CreateAssistant => {
                    self.open_fabushi_creator_modal(cx);
                }
                SettingsPluginsEvent::OpenPublishStudio => {
                    self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
                    self.miniapp_studio_open_chat_publish_flow(
                        crate::views::content_hub::MiniAppStudioTab::FappPackage,
                        cx,
                    );
                }
                SettingsPluginsEvent::RefreshAll => {
                    self.sync_fapp_contributions(cx);
                    self.refresh_miniapps_catalog(None, cx);
                    self.refresh_marketplace_from_server(cx);
                    self.refresh_tasks_and_mcp(cx);
                    self.sync_marketplace_bots_and_skills(cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                SettingsPluginsEvent::TogglePluginEnabled { app_id, enabled } => {
                    let action = if *enabled {
                        crate::components::bots::fapp_host_ui::FappManageAction::Reenable {
                            app_id: app_id.clone(),
                        }
                    } else {
                        crate::components::bots::fapp_host_ui::FappManageAction::Disable {
                            app_id: app_id.clone(),
                        }
                    };
                    self.handle_fapp_manage_action(action, cx);
                }
                SettingsPluginsEvent::OpenPluginApp { app_id } => {
                    self.cleanup_settings_panel_if_active(cx);
                    let _ = self.launch_installed_fapp_offline(app_id, cx);
                }
                SettingsPluginsEvent::RunPluginAutomation {
                    app_id,
                    automation_id,
                } => {
                    let action = fabushi_harness::apps::HostShellAction {
                        app_id: app_id.clone(),
                        method: "workflow.trigger".to_string(),
                        payload: serde_json::json!({
                            "workflowId": automation_id,
                        }),
                    };
                    self.dispatch_fapp_workflow_trigger(&action, cx);
                    self.enqueue_localized_non_chat_toast(
                        "已触发插件自动化运行",
                        "Plugin automation triggered",
                        2400,
                        cx,
                    );
                }
                SettingsPluginsEvent::RollbackPlugin { app_id } => {
                    self.handle_fapp_manage_action(
                        crate::components::bots::fapp_host_ui::FappManageAction::Rollback {
                            app_id: app_id.clone(),
                        },
                        cx,
                    );
                }
                SettingsPluginsEvent::UninstallPlugin { app_id, purge_data } => {
                    self.handle_fapp_manage_action(
                        crate::components::bots::fapp_host_ui::FappManageAction::Uninstall {
                            app_id: app_id.clone(),
                            purge_data: *purge_data,
                        },
                        cx,
                    );
                }
                SettingsPluginsEvent::OpenApp {
                    id,
                    bot_username,
                    short_name,
                    web_url,
                    is_hosted_fapp,
                    new_tab,
                } => {
                    self.cleanup_settings_panel_if_active(cx);
                    if *is_hosted_fapp {
                        if *new_tab {
                            let _ = self.launch_installed_hosted_url_app_with_policy(
                                id,
                                crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::NewTab,
                                cx,
                            );
                        } else {
                            let _ = self.launch_installed_hosted_url_app(id, cx);
                        }
                    } else {
                        let url_opt = (!web_url.trim().is_empty()).then(|| web_url.clone());
                        if *new_tab {
                            self.launch_miniapp_online_new_tab(
                                bot_username,
                                short_name,
                                None,
                                MiniAppLaunchMode::DirectLink,
                                None,
                                url_opt,
                                cx,
                            );
                        } else {
                            self.launch_miniapp_online_explicit(
                                bot_username,
                                short_name,
                                None,
                                MiniAppLaunchMode::DirectLink,
                                None,
                                url_opt,
                                cx,
                            );
                        }
                    }
                }
                SettingsPluginsEvent::RemoveApp {
                    id,
                    bot_username,
                    short_name,
                    is_hosted_fapp,
                } => {
                    if *is_hosted_fapp {
                        let host = self.ensure_fapp_host();
                        match host.uninstall_hosted_app(id) {
                            Ok(_) => {
                                self.sync_fapp_contributions(cx);
                                self.enqueue_localized_non_chat_toast(
                                    "已移除网页应用",
                                    "Web app removed",
                                    2600,
                                    cx,
                                );
                            }
                            Err(err) => {
                                let is_zh = self.active_lang_id().starts_with("zh");
                                let msg = if is_zh {
                                    format!("移除应用失败: {err}")
                                } else {
                                    format!("Failed to remove app: {err}")
                                };
                                self.show_non_chat_toast(msg, 3400, cx);
                            }
                        }
                    } else {
                        self.remove_saved_online_miniapp_and_sync(
                            bot_username.clone(),
                            short_name.clone(),
                            cx,
                        );
                    }
                }
                SettingsPluginsEvent::ToggleAssistantEnabled {
                    bot_user_id,
                    enabled,
                } => {
                    if *bot_user_id > 0 {
                        let hidden = !*enabled;
                        if let Some(fb) = self
                            .miniapps
                            .fabushi_bots
                            .iter_mut()
                            .find(|b| b.bot_user_id == *bot_user_id)
                        {
                            fb.hidden_from_sidebar = hidden;
                        }
                        self.patch_fabushi_bot_from_ui(
                            *bot_user_id as u64,
                            gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                                hidden_from_sidebar: Some(hidden),
                                ..Default::default()
                            },
                            None,
                            cx,
                        );
                        self.sync_settings_plugins_snapshot(cx);
                    }
                }
                SettingsPluginsEvent::OpenAssistantChat {
                    bot_user_id,
                    username,
                    chat_id,
                } => {
                    self.cleanup_settings_panel_if_active(cx);
                    if let Some(cid) = chat_id.filter(|&c| c > 0) {
                        let title_hint = (!username.trim().is_empty()).then(|| username.clone());
                        self.open_or_select_chat(cid as u64, title_hint, true, cx);
                    } else if !username.trim().is_empty() {
                        self.open_bot_chat_by_username(username, cx);
                    } else if *bot_user_id > 0 {
                        let display_name = self
                            .miniapps
                            .fabushi_bots
                            .iter()
                            .find(|b| b.bot_user_id == *bot_user_id)
                            .map(|b| b.display_name.clone())
                            .or_else(|| {
                                self.miniapps
                                    .my_bots
                                    .iter()
                                    .find(|b| b.bot_user_id == *bot_user_id)
                                    .map(|b| b.display_name.clone())
                            })
                            .unwrap_or_else(|| format!("Bot #{bot_user_id}"));
                        self.open_bot_message_chat_or_prestart(
                            *bot_user_id as u64,
                            username,
                            &display_name,
                            "",
                            None,
                            false,
                            cx,
                        );
                    }
                }
                SettingsPluginsEvent::OpenAssistantProfile {
                    bot_user_id,
                    username,
                } => {
                    let target = if !username.trim().is_empty() {
                        username.clone()
                    } else if *bot_user_id > 0 {
                        bot_user_id.to_string()
                    } else {
                        String::new()
                    };
                    if !target.is_empty() {
                        self.open_bot_profile_popup(&target, cx);
                    }
                }
                SettingsPluginsEvent::ToggleMcpServerEnabled { server_id, enabled } => {
                    if let Some(rt) = self.ensure_native_openbot_runtime() {
                        if let Ok(servers) = rt.mcp().list_servers() {
                            if let Some(mut srv) = servers.into_iter().find(|s| s.id == *server_id)
                            {
                                srv.enabled = *enabled;
                                if let Err(err) = rt.mcp().save_server(srv) {
                                    let is_zh = self.active_lang_id().starts_with("zh");
                                    let msg = if is_zh {
                                        format!("保存 MCP 配置失败: {err}")
                                    } else {
                                        format!("Failed to save MCP server: {err}")
                                    };
                                    self.show_non_chat_toast(msg, 3200, cx);
                                }
                            }
                        }
                    }
                    self.sync_marketplace_connections_to_local_fabushi(cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                SettingsPluginsEvent::ProbeMcpServer { server_id } => {
                    let probe_id = if server_id.contains(':') {
                        server_id.clone()
                    } else if self
                        .ensure_native_openbot_runtime()
                        .and_then(|rt| rt.mcp().list_servers().ok())
                        .is_some_and(|list| list.iter().any(|s| s.id == *server_id))
                    {
                        format!("custom:{server_id}")
                    } else {
                        server_id.clone()
                    };
                    self.handle_marketplace_probe_app(probe_id, cx);
                }
                SettingsPluginsEvent::EditMcpServer { server_id } => {
                    let existing_srv = self
                        .ensure_native_openbot_runtime()
                        .and_then(|rt| rt.mcp().list_servers().ok())
                        .and_then(|list| list.into_iter().find(|s| s.id == *server_id));
                    self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
                    self.content_hub.update(cx, |hub, hcx| {
                        if let Some(ref srv) = existing_srv {
                            hub.marketplace.custom_form.load_from_server(srv);
                        } else {
                            hub.marketplace.custom_form.reset_new();
                            hub.marketplace.custom_form.edit_server_id = Some(server_id.clone());
                        }
                        hub.marketplace.push_route(MarketplaceRoute::CustomServerForm {
                            edit_server_id: Some(server_id.clone()),
                        });
                        hcx.notify();
                    });
                }
                SettingsPluginsEvent::RemoveMcpServer { server_id } => {
                    self.handle_marketplace_remove_custom_mcp(server_id.clone(), cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                SettingsPluginsEvent::ToggleSkillEnabled {
                    name,
                    enabled,
                    is_system,
                } => {
                    self.toggle_personal_or_system_skill(name.clone(), *enabled, *is_system, cx);
                }
                SettingsPluginsEvent::ApproveSkill { name } => {
                    self.tasks_workspace.update(cx, |w, wcx| {
                        if let Some(sk) = w
                            .skills
                            .iter_mut()
                            .find(|s| s.name.trim().eq_ignore_ascii_case(name.trim()))
                        {
                            sk.approved = true;
                            wcx.notify();
                        }
                    });
                    if self.is_authenticated {
                        self.handle_tasks_workspace_action(
                            crate::views::global_tasks_workspace::TasksWorkspaceAction::ApproveSkill(
                                name.clone(),
                            ),
                            cx,
                        );
                    }
                    self.sync_marketplace_bots_and_skills(cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                SettingsPluginsEvent::DeleteSkill { name } => {
                    self.tasks_workspace.update(cx, |w, wcx| {
                        w.skills
                            .retain(|s| !s.name.trim().eq_ignore_ascii_case(name.trim()));
                        wcx.notify();
                    });
                    if let Some(rt) = self.ensure_native_openbot_runtime() {
                        for ag in rt.agents().list_agents() {
                            if let Ok(sks) = rt.skills().list_skills(&ag.id) {
                                for sk in sks {
                                    if sk.slug.trim().eq_ignore_ascii_case(name.trim())
                                        || sk.name.trim().eq_ignore_ascii_case(name.trim())
                                        || sk.skill_id == *name
                                    {
                                        rt.skills().remove_skill(&ag.id, &sk.slug);
                                    }
                                }
                            }
                        }
                    }
                    if self.is_authenticated {
                        self.handle_tasks_workspace_action(
                            crate::views::global_tasks_workspace::TasksWorkspaceAction::DeleteSkill(
                                name.clone(),
                            ),
                            cx,
                        );
                    }
                    self.sync_marketplace_bots_and_skills(cx);
                    self.sync_settings_plugins_snapshot(cx);
                }
                SettingsPluginsEvent::OpenCompanionBotChat {
                    bot_user_id,
                    username,
                } => {
                    self.cleanup_settings_panel_if_active(cx);
                    let resolved_cid = self.lookup_bot_dm_chat_id(
                        *bot_user_id,
                        (!username.trim().is_empty()).then_some(username.as_str()),
                        cx,
                    );
                    if let Some(cid) = resolved_cid.filter(|&c| c > 0) {
                        let title_hint = (!username.trim().is_empty()).then(|| username.clone());
                        self.open_or_select_chat(cid as u64, title_hint, true, cx);
                    } else if !username.trim().is_empty() {
                        self.open_bot_chat_by_username(username, cx);
                    } else if let Some(uid) = bot_user_id.filter(|&id| id > 0) {
                        self.open_bot_message_chat_or_prestart(
                            uid as u64,
                            username,
                            username,
                            "",
                            None,
                            false,
                            cx,
                        );
                    }
                }
            },
            SettingsRouterEvent::CheckForUpdates => self.trigger_update_check(true, cx),
            SettingsRouterEvent::TriggerOneClickUpdate => self.trigger_one_click_update(cx),
            SettingsRouterEvent::OpenWhatsNew => self.open_whats_new_dialog(cx),
            SettingsRouterEvent::ShowToast(msg) => self.show_non_chat_toast(msg.clone(), 2400, cx),
        }
    }

    /// Constructs a session-authenticated typed [`BillingClient`] for live `/api/v1/billing/*` RPCs.
    pub fn billing_client_for_session(&self) -> Option<BillingClient> {
        let token = self.session_sync.session_token.as_ref()?.trim();
        if token.is_empty() {
            return None;
        }
        Some(BillingClient::new(self.client.http_client.clone()).with_token(token.to_string()))
    }

    /// Constructs a session-authenticated typed [`IntegrationsClient`] for live `/api/v1/integrations/*` RPCs.
    pub fn integrations_client_for_session(&self) -> Option<IntegrationsClient> {
        let token = self.session_sync.session_token.as_ref()?.trim();
        if token.is_empty() {
            return None;
        }
        Some(IntegrationsClient::new(self.client.http_client.clone()).with_token(token.to_string()))
    }

    /// Attaches [`IntegrationsClient`] to `SettingsAiProvidersSections` and hydrates live
    /// `/api/v1/integrations` + `/api/v1/credentials` state for the unified Connect Provider Modal.
    pub fn refresh_live_integrations_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.integrations_client_for_session() else {
            return;
        };
        let attached = client.clone();
        self.settings_router.update(cx, |sr, scx| {
            let sap = sr.ensure_ai_providers(scx);
            sap.update(scx, |ap, ap_cx| ap.set_integrations_client(attached, ap_cx));
        });
        self.spawn_authed_shell_fut(
            cx,
            move |fence| async move {
                let ic = IntegrationsClient::new(fence.client.http_client.clone())
                    .with_token(fence.token.clone());
                let integrations = ic.list_integrations().await.ok().map(|r| r.integrations);
                let credentials = ic.list_credentials(None).await.ok().map(|r| r.credentials);
                (integrations, credentials)
            },
            |shell, (integ_opt, creds_opt), cx| {
                if integ_opt.is_none() && creds_opt.is_none() {
                    return;
                }
                let integrations = integ_opt.unwrap_or_default();
                let credentials = creds_opt.unwrap_or_default();
                shell.settings_router.update(cx, |sr, scx| {
                    let sap = sr.ensure_ai_providers(scx);
                    sap.update(scx, |ap, ap_cx| {
                        ap.sync_connect_catalog(integrations, credentials, ap_cx);
                    });
                });
                cx.notify();
            },
        );
    }

    /// Opens the unified GPUI Connect Provider Modal (`OC-F28`) with live `IntegrationsClient` wired.
    pub fn open_connect_provider_modal(
        &mut self,
        initial_provider_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.close_usage_dialog(cx);
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
        self.refresh_live_integrations_catalog(cx);
        self.settings_router.update(cx, |sr, scx| {
            let sap = sr.ensure_ai_providers(scx);
            sap.update(scx, |ap, ap_cx| {
                ap.open_connect_modal(initial_provider_id, ap_cx);
            });
        });
        cx.notify();
    }

    /// Opens the unified Fabushi Subscription & Billing Center (`SettingsSectionType::Billing`)
    /// focused on the requested sub-tab and refreshes live `/api/v1/billing/*` state.
    pub fn open_billing_center(&mut self, tab: BillingCenterTab, cx: &mut Context<Self>) {
        if !self.require_auth_or_prompt_login(
            "登录后查看套餐与钱包",
            "Sign in to view plans & wallet",
            cx,
        ) {
            return;
        }
        self.close_usage_dialog(cx);
        self.settings_router.update(cx, |sr, scx| {
            let sb = sr.ensure_billing(scx);
            sb.update(scx, |b, bcx| {
                b.set_tab(tab);
                bcx.notify();
            });
        });
        self.navigate_settings_to(SettingsSectionType::Billing, cx);
        self.refresh_live_billing_center(cx);
    }

    fn sync_live_billing_summary_to_shell(
        &mut self,
        is_paid: bool,
        credit_balance_micros: i64,
        extra_usage_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.session_go_limit_tray.update(cx, |tray, tcx| {
            tray.extra_usage_enabled = extra_usage_enabled;
            tray.credit_balance_micros = credit_balance_micros;
            if (extra_usage_enabled && credit_balance_micros > 0)
                || (tray.is_insufficient_funds && credit_balance_micros > 0)
            {
                tray.visible = false;
                tray.is_insufficient_funds = false;
            }
            tcx.notify();
        });
        if is_paid {
            self.session_free_limit_panel.update(cx, |panel, pcx| {
                if panel.is_limited() {
                    let _ = panel.on_paid_provider_connected();
                    pcx.notify();
                }
            });
        }
        if let Some(ref dlg) = self.usage_dialog {
            dlg.update(cx, |d, dcx| {
                d.apply_billing_summary_snapshot(credit_balance_micros, extra_usage_enabled);
                dcx.notify();
            });
        }
        let formatted_balance = format_usd_micros(credit_balance_micros);
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_credits_balance_label(Some(formatted_balance));
            scx.notify();
        });
        if let Some(ws) = self.openbot_workspace.clone() {
            let credits = credit_balance_micros.max(0) / 10_000;
            ws.update(cx, |w, wcx| {
                if w.usage_credits.wallet_balance_credits != credits {
                    w.usage_credits.wallet_balance_credits = credits;
                    wcx.notify();
                }
            });
        }
    }

    /// Intercepts `429 provider.go-limit`, `429 provider.free-limit`, and `402 insufficient_funds`
    /// errors from Fabushi Cloud inference turns and surfaces the corresponding composer tray
    /// (`SessionGoLimitTray` or `SessionFreeLimitPanel`) with 1-click recovery actions.
    pub fn intercept_fabushi_quota_error(&mut self, err: &str, cx: &mut Context<Self>) -> bool {
        use crate::views::composer::limit_tray::{
            FabushiQuotaErrorKind, classify_fabushi_quota_error,
        };
        let Some(kind) = classify_fabushi_quota_error(err) else {
            return false;
        };
        let (credit_balance_micros, extra_usage_enabled) = self
            .settings_router
            .read(cx)
            .settings_billing
            .as_ref()
            .map(|sb| {
                let b = sb.read(cx);
                (b.credit_balance_micros, b.extra_usage_enabled)
            })
            .unwrap_or((0, false));
        match kind {
            FabushiQuotaErrorKind::GoLimit {
                window_name,
                resets_at_ms,
            } => {
                self.session_go_limit_tray.update(cx, |tray, tcx| {
                    tray.show_go_limit(
                        window_name,
                        resets_at_ms,
                        extra_usage_enabled,
                        credit_balance_micros,
                    );
                    tcx.notify();
                });
                self.refresh_live_billing_center(cx);
            }
            FabushiQuotaErrorKind::InsufficientFunds { detail } => {
                self.session_go_limit_tray.update(cx, |tray, tcx| {
                    tray.show_insufficient_funds(credit_balance_micros, detail);
                    tcx.notify();
                });
                self.refresh_live_billing_center(cx);
            }
            FabushiQuotaErrorKind::FreeLimit {
                retry_after_ms,
                reason,
            } => {
                let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                self.session_free_limit_panel.update(cx, |panel, pcx| {
                    let _ = panel.on_free_limit_hit(now_ms, retry_after_ms, reason);
                    pcx.notify();
                });
                self.refresh_live_billing_center(cx);
            }
        }
        cx.notify();
        true
    }

    /// Handles server-pushed `UpdateEvent::BotActivityChanged` frames carrying
    /// `state = "billing_updated:<reason>"` without ever polluting any chat typing indicator.
    pub fn handle_ws_billing_updated_event(
        &mut self,
        state: &str,
        detail: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let reason = state
            .strip_prefix("billing_updated:")
            .unwrap_or(state)
            .trim();
        let parsed_detail = detail
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let order_id = parsed_detail
            .as_ref()
            .and_then(|v| v.get("order_id").and_then(serde_json::Value::as_str))
            .map(str::to_string);
        let plan_label = parsed_detail
            .as_ref()
            .and_then(|v| v.get("plan_tier").and_then(serde_json::Value::as_str))
            .map(str::to_string);
        let new_balance = parsed_detail
            .as_ref()
            .and_then(|v| v.get("credit_balance_micros").and_then(serde_json::Value::as_i64));

        if let Some(ref oid) = order_id {
            self.settings_router.update(cx, |sr, scx| {
                if let Some(sb) = sr.settings_billing.clone() {
                    sb.update(scx, |b, bcx| {
                        if b.last_checkout
                            .as_ref()
                            .is_some_and(|c| c.order_id == *oid)
                        {
                            b.mark_active_checkout_paid(oid);
                            bcx.notify();
                        }
                    });
                }
            });
        }

        let is_zh = self.active_lang_id().starts_with("zh");
        let toast = match (plan_label.as_deref(), new_balance) {
            (Some(plan), Some(bal)) => {
                let bal_str = format_usd_micros(bal);
                if is_zh {
                    format!("订阅与额度已实时更新：{plan} · 余额 {bal_str}")
                } else {
                    format!("Billing updated: {plan} · Balance {bal_str}")
                }
            }
            _ if reason.contains("paid")
                || reason.contains("stripe")
                || reason.contains("alipay")
                || reason.contains("wechat")
                || reason.contains("redeem") =>
            {
                tr_str(
                    self.active_lang_id(),
                    "支付已完成，订阅方案与额度已实时到账！",
                    "Payment confirmed — subscription and credits are live!",
                )
                .to_string()
            }
            _ => tr_str(
                self.active_lang_id(),
                "订阅与账单状态已实时同步",
                "Billing & subscription state synced",
            )
            .to_string(),
        };
        self.show_non_chat_toast(toast, 3400, cx);
        self.refresh_live_billing_center(cx);
        if let Some(ref dlg) = self.usage_dialog {
            dlg.update(cx, |d, dcx| d.refresh_from_server(dcx));
        }
        cx.notify();
    }

    /// Refreshes live billing state when the desktop window regains OS focus after an external
    /// browser checkout (e.g. Stripe Checkout / Billing Portal) or while viewing Billing settings.
    pub fn on_window_activated_billing_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.session_sync.session_token.is_none() {
            return;
        }
        let has_pending_checkout = self
            .settings_router
            .read(cx)
            .settings_billing
            .as_ref()
            .is_some_and(|sb| sb.read(cx).has_pending_external_checkout());
        let viewing_billing = self.active_panel == ActiveWorkspacePanel::Settings
            && matches!(
                self.settings_router.read(cx).settings_section,
                SettingsSectionType::Billing
                    | SettingsSectionType::Premium
                    | SettingsSectionType::Credits
            );
        if has_pending_checkout || viewing_billing {
            self.refresh_live_billing_center(cx);
            if let Some(ref dlg) = self.usage_dialog {
                dlg.update(cx, |d, dcx| d.refresh_from_server(dcx));
            }
        }
        self.on_window_activated_browser_sync(cx);
    }

    /// Attaches [`BillingClient`] to the unified `SettingsBillingSections` center and composer
    /// limit tray, hydrating live summary, plans, scoped API keys, and workspace budgets from
    /// `/api/v1/billing/*` without eagerly allocating legacy wrapper views.
    pub fn refresh_live_billing_center(&mut self, cx: &mut Context<Self>) {
        let Some(billing_client) = self.billing_client_for_session() else {
            return;
        };
        let attached_for_billing = billing_client.clone();
        let attached_for_tray = billing_client.clone();
        self.session_go_limit_tray.update(cx, |tray, _| {
            tray.attach_billing_client(attached_for_tray);
        });
        self.settings_router.update(cx, |sr, scx| {
            let sb = sr.ensure_billing(scx);
            sb.update(scx, |b, _| b.attach_billing_client(attached_for_billing));
            if let Some(sprem) = sr.settings_premium.clone() {
                let c = billing_client.clone();
                sprem.update(scx, |p, _| p.attach_billing_client(c));
            }
            if let Some(scred) = sr.settings_credits.clone() {
                let c = billing_client.clone();
                scred.update(scx, |cr, _| cr.attach_billing_client(c));
            }
        });
        self.spawn_authed_shell_fut(
            cx,
            move |fence| async move {
                let client = BillingClient::new(fence.client.http_client.clone())
                    .with_token(fence.token.clone());
                let summary = client.get_summary().await.ok();
                let plans = client.get_plans().await.ok();
                let keys = client.list_api_keys().await.ok().map(|r| r.api_keys);
                let budgets = client.list_budgets().await.ok().map(|r| r.budgets);
                let hosted_models = client.list_hosted_models().await.ok();
                (summary, plans, keys, budgets, hosted_models)
            },
            |shell, (summary_opt, plans_opt, keys_opt, budgets_opt, hosted_models_opt), cx| {
                shell.settings_router.update(cx, |sr, scx| {
                    let sb = sr.ensure_billing(scx);
                    sb.update(scx, |b, bcx| {
                        if let Some(ref summary) = summary_opt {
                            b.apply_summary(summary.clone());
                        }
                        if let Some(ref plans) = plans_opt {
                            b.apply_plans(plans.clone());
                        }
                        if let Some(ref keys) = keys_opt {
                            b.apply_api_keys(keys.clone());
                        }
                        if let Some(ref budgets) = budgets_opt {
                            b.apply_budgets(budgets.clone());
                        }
                        if let Some(ref hm) = hosted_models_opt {
                            if summary_opt.is_none() {
                                b.hosted_gateway_ready = Some(hm.hosted_gateway_ready);
                                b.hosted_models_count = hm
                                    .models
                                    .iter()
                                    .filter(|m| m.available)
                                    .count() as u32;
                            }
                        }
                        bcx.notify();
                    });
                    if let Some(sprem) = sr.settings_premium.clone() {
                        sprem.update(scx, |p, pcx| {
                            if let Some(ref summary) = summary_opt {
                                p.sync_billing_summary(summary.clone());
                            }
                            if let Some(ref plans) = plans_opt {
                                p.sync_billing_plans(plans.clone());
                            }
                            if let Some(ref keys) = keys_opt {
                                p.sync_api_keys(keys.clone());
                            }
                            if let Some(ref budgets) = budgets_opt {
                                p.sync_budgets(budgets.clone());
                            }
                            pcx.notify();
                        });
                    }
                    if let Some(scred) = sr.settings_credits.clone() {
                        scred.update(scx, |c, ccx| {
                            if let Some(ref summary) = summary_opt {
                                c.sync_billing_summary(summary.clone());
                            }
                            ccx.notify();
                        });
                    }
                    if let Some(ref summary) = summary_opt {
                        let is_paid = summary.plan_tier.is_go_plan();
                        if let Some(sm) = sr.settings_main.clone() {
                            sm.update(scx, |m, mcx| {
                                m.profile.is_premium = is_paid;
                                mcx.notify();
                            });
                        }
                        if let Some(si) = sr.settings_information.clone() {
                            si.update(scx, |info, icx| {
                                info.is_premium = is_paid;
                                icx.notify();
                            });
                        }
                    }
                });
                if summary_opt.is_some() || hosted_models_opt.is_some() {
                    let base_url = shell.client.http_client.base_url.clone();
                    let snap = crate::views::app_shell::shell_magpie_sync::update_cached_fabushi_hosted_snapshot(
                        &base_url,
                        shell.session_sync.user_id,
                        |s| {
                            if let Some(ref summary) = summary_opt {
                                s.plan_tier = Some(summary.plan_tier);
                                s.credit_balance_micros = summary.credit_balance_micros;
                                s.extra_usage_enabled = summary.extra_usage_enabled;
                                s.hosted_gateway_ready = Some(summary.hosted_gateway_ready);
                                if summary.hosted_models_count > 0 {
                                    s.hosted_models_count = summary.hosted_models_count;
                                }
                                s.free_daily_used = summary.free_daily_requests_used;
                                s.free_daily_limit = summary.free_daily_requests_limit;
                            }
                            if let Some(ref hm) = hosted_models_opt {
                                if s.plan_tier.is_none() {
                                    s.plan_tier = hm.plan_tier;
                                }
                                s.hosted_gateway_ready = Some(hm.hosted_gateway_ready);
                                let mut ids = Vec::new();
                                let mut tiers = std::collections::BTreeMap::new();
                                for m in &hm.models {
                                    tiers.insert(
                                        m.model_id.to_ascii_lowercase(),
                                        m.tier.clone(),
                                    );
                                    if m.available {
                                        ids.push(m.model_id.clone());
                                    }
                                }
                                if !ids.is_empty() {
                                    s.hosted_models_count = ids.len() as u32;
                                    s.model_ids = ids;
                                }
                                if !tiers.is_empty() {
                                    s.model_tiers = tiers;
                                }
                            }
                        },
                    );
                    shell.sync_fabushi_cloud_snapshot_to_views(snap, cx);
                }
                if let Some(ref summary) = summary_opt {
                    shell.sync_live_billing_summary_to_shell(
                        summary.plan_tier.is_go_plan(),
                        summary.credit_balance_micros,
                        summary.extra_usage_enabled,
                        cx,
                    );
                }
                cx.notify();
            },
        );
    }

    /// Instantiates a live [`UsageDialogView`] pre-populated with polled provider quota rings
    /// and wired to [`BillingClient`] for live `/api/v1/billing/usage/limits` telemetry (`OC-F30`).
    pub fn build_live_usage_dialog(&mut self, cx: &mut Context<Self>) -> Entity<UsageDialogView> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let billing = self.billing_client_for_session();
        let live_rings = self
            .openbot_workspace
            .as_ref()
            .map(|ws| ws.read(cx).usage_rings.clone())
            .filter(|rings| !rings.is_empty())
            .unwrap_or_else(|| self.apple_sidebar.read(cx).usage_ring_metrics.clone());
        cx.new(|vcx| {
            let mut view = UsageDialogView::new(pal, &lang);
            view.open();
            view.apply_provider_rings(live_rings);
            if let Some(client) = billing {
                view.attach_billing_client(client);
                view.refresh_from_server(vcx);
            }
            view
        })
    }

    /// Mounts and opens the live [`UsageDialogView`] overlay in `AppShell`, subscribing to all
    /// outbound [`UsageDialogEvent`] actions (`SwitchModel`, `EnableExtraUsage`, `OpenBillingTopUp`,
    /// `OpenConnectProvider`, `Refresh`, `Close`).
    pub fn open_live_usage_dialog(&mut self, cx: &mut Context<Self>) {
        self.close_command_palette(cx);
        let dlg = self.build_live_usage_dialog(cx);
        cx.subscribe(&dlg, |shell, _, ev: &UsageDialogEvent, cx| {
            shell.handle_usage_dialog_event(ev.clone(), cx);
        })
        .detach();
        self.overlay_stack.activate("modal");
        self.usage_dialog = Some(dlg);
        cx.notify();
    }

    /// Dismisses the mounted [`UsageDialogView`] overlay and removes its modal stack entry.
    pub fn close_usage_dialog(&mut self, cx: &mut Context<Self>) {
        self.overlay_stack.deactivate("modal");
        if self.usage_dialog.take().is_some() {
            cx.notify();
        }
    }

    /// Handles outbound actions emitted by the mounted [`UsageDialogView`].
    pub fn handle_usage_dialog_event(&mut self, event: UsageDialogEvent, cx: &mut Context<Self>) {
        match event {
            UsageDialogEvent::Close => self.close_usage_dialog(cx),
            UsageDialogEvent::Refresh => {
                self.refresh_live_provider_usage_rings(cx);
                self.refresh_live_billing_center(cx);
            }
            UsageDialogEvent::SwitchModel {
                provider_id,
                model_id,
            } => {
                let active_chat_id = self.stage.read(cx).active_chat_id;
                self.stage.update(cx, |st, scx| {
                    st.active_model_label = model_id.clone();
                    st.session_hud.model_label = model_id.clone();
                    scx.notify();
                });
                if let Some(ref dlg) = self.usage_dialog {
                    dlg.update(cx, |d, dcx| {
                        d.set_active_model(Some(provider_id.clone()), Some(model_id.clone()));
                        dcx.notify();
                    });
                }
                self.switch_active_settings_model(
                    Some(provider_id),
                    model_id.clone(),
                    active_chat_id,
                    cx,
                );
                let msg = if self.active_lang_id().starts_with("zh") {
                    format!("已切换默认模型至 {model_id}")
                } else {
                    format!("Switched model to {model_id}")
                };
                self.show_non_chat_toast(msg, 2400, cx);
                self.close_usage_dialog(cx);
            }
            UsageDialogEvent::EnableExtraUsage => {
                if let Some(client) = self.billing_client_for_session() {
                    self.spawn_authed_shell_fut(
                        cx,
                        move |_| async move { client.set_extra_usage(true).await },
                        |shell, res, cx| {
                            match res {
                                Ok(_) => {
                                    shell.enqueue_localized_non_chat_toast(
                                        "已开启超额用量",
                                        "Extra Usage enabled",
                                        2400,
                                        cx,
                                    );
                                    shell.refresh_live_billing_center(cx);
                                }
                                Err(err) => {
                                    shell.show_non_chat_toast(
                                        format!("Enable Extra Usage failed: {err}"),
                                        2800,
                                        cx,
                                    );
                                }
                            }
                            if let Some(ref dlg) = shell.usage_dialog {
                                dlg.update(cx, |d, dcx| d.refresh_from_server(dcx));
                            }
                        },
                    );
                } else {
                    self.open_billing_center(BillingCenterTab::Plans, cx);
                }
            }
            UsageDialogEvent::OpenBillingTopUp => {
                self.open_billing_center(BillingCenterTab::CreditsAndInvoices, cx);
            }
            UsageDialogEvent::OpenConnectProvider => {
                self.open_connect_provider_modal(None, cx);
            }
        }
    }

    /// Handles outbound actions from the mounted composer [`SessionGoLimitTray`] and [`SessionFreeLimitPanel`].
    pub fn handle_limit_tray_event(&mut self, event: LimitTrayEvent, cx: &mut Context<Self>) {
        match event {
            LimitTrayEvent::EnableExtraUsage => {
                self.handle_usage_dialog_event(UsageDialogEvent::EnableExtraUsage, cx);
            }
            LimitTrayEvent::ExtraUsageEnabled => {
                self.enqueue_localized_non_chat_toast(
                    "已开启超额用量，将继续使用预充额度",
                    "Extra Usage enabled — overflowing to prepaid credits",
                    2400,
                    cx,
                );
                self.refresh_live_billing_center(cx);
            }
            LimitTrayEvent::SwitchToFreeModel {
                provider_id,
                model_id,
            } => {
                self.handle_usage_dialog_event(
                    UsageDialogEvent::SwitchModel {
                        provider_id,
                        model_id,
                    },
                    cx,
                );
            }
            LimitTrayEvent::OpenSubscribe => {
                self.open_billing_center(BillingCenterTab::Plans, cx);
            }
            LimitTrayEvent::OpenBillingTopUp => {
                self.open_billing_center(BillingCenterTab::CreditsAndInvoices, cx);
            }
            LimitTrayEvent::OpenConnectProvider(pid) => {
                self.open_connect_provider_modal(pid, cx);
            }
            LimitTrayEvent::Dismissed => {
                cx.notify();
            }
        }
    }
}
