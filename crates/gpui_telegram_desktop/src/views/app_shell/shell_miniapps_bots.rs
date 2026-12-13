//! Mini-App overlay lifecycle, bot creator modal orchestration, and inline bot button handlers.

use gpui::{AppContext, AsyncApp, ClipboardItem, Context, Entity, WeakEntity};
use gpui_telegram_proto::miniapp_contracts::{
    AllowSendMessageRequest, BotRegistryEntry, CreateBotRequest, FabushiBotSummaryDto,
    MiniAppControlMode, MiniAppLaunchMode, MiniAppTakeoverEvent, MiniAppWebMcpResponse,
    derive_safe_agent_id, normalize_fabushi_avatar_color, normalize_fabushi_avatar_shape,
    parse_miniapp_uri,
};

use crate::components::bots::bot_attach_web_view::{
    BotAttachWebView, BotWebViewInputTarget, BotWebViewPendingAction, MiniAppPresentationMode,
};
use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::resolve_active_target_chat_id;
use crate::views::app_shell::shell_state::miniapp_cache_key;
use crate::views::app_shell::shell_truth::{ClientCallFence, is_safe_inline_external_url};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::boxes::peers::bot_profile_box::{BotProfileBox, BotProfileBoxAction};
use crate::views::boxes::peers::create_managed_bot_box::CreateManagedBotBoxPeers;
use crate::views::shell::AppShell;
use crate::views::stage::cards::{InlineButtonType, MessageContent};

enum CloudStorageOp {
    Refresh,
    Set { key: String, value: String },
    Delete { key: String },
}

fn upsert_fabushi_bot_summary(shell: &mut AppShell, summary: FabushiBotSummaryDto) {
    if let Some(slot) = shell
        .miniapps
        .fabushi_bots
        .iter_mut()
        .find(|b| b.bot_user_id == summary.bot_user_id)
    {
        *slot = summary;
    } else {
        shell.miniapps.fabushi_bots.push(summary);
    }
}

pub fn fabushi_summary_from_bot_registry(
    bot: &BotRegistryEntry,
    companion_chat_id: Option<i64>,
    fallback_shape: Option<&str>,
    fallback_color: Option<&str>,
) -> FabushiBotSummaryDto {
    let agent_id = if bot.agent_id.trim().is_empty() {
        derive_safe_agent_id(None, &bot.username, bot.bot_user_id)
    } else {
        bot.agent_id.clone()
    };
    let raw_shape = if bot.avatar_shape.trim().is_empty() {
        fallback_shape.unwrap_or("")
    } else {
        bot.avatar_shape.as_str()
    };
    let raw_color = if bot.avatar_color.trim().is_empty() {
        fallback_color.unwrap_or("")
    } else {
        bot.avatar_color.as_str()
    };
    let avatar_shape = normalize_fabushi_avatar_shape(raw_shape, &agent_id);
    let avatar_color = normalize_fabushi_avatar_color(raw_color, &agent_id);
    let description = if !bot.ai_persona.trim().is_empty() {
        bot.ai_persona.clone()
    } else {
        bot.description.clone()
    };
    FabushiBotSummaryDto {
        bot_user_id: bot.bot_user_id,
        owner_user_id: bot.owner_user_id,
        agent_id,
        username: bot.username.clone(),
        display_name: bot.display_name.clone(),
        description,
        title: bot.about.clone(),
        avatar_shape,
        avatar_color,
        preferred_model: bot.preferred_model.clone(),
        thinking_level: if bot.thinking_level.trim().is_empty() {
            "medium".to_string()
        } else {
            bot.thinking_level.clone()
        },
        approval_mode: if bot.approval_mode.trim().is_empty() {
            "prompt".to_string()
        } else {
            bot.approval_mode.clone()
        },
        toolset_preset: if bot.toolset_preset.trim().is_empty() {
            "full".to_string()
        } else {
            bot.toolset_preset.clone()
        },
        notify_on_agent_updates: true,
        hidden_from_sidebar: false,
        memory_entries_count: 0,
        skills_count: 0,
        execution_state: "idle".to_string(),
        companion_chat_id,
        coding_agent: bot.coding_agent.clone(),
    }
}

fn set_bot_box_error(
    box_weak: &WeakEntity<CreateManagedBotBoxPeers>,
    err: impl std::fmt::Display,
    cx: &mut Context<AppShell>,
) {
    let msg = format!("❌ {}", err);
    let _ = box_weak.update(cx, |b, b_cx| {
        b.is_submitting = false;
        b.status_message = Some(msg);
        b_cx.notify();
    });
}

fn spawn_cloud_storage_op(
    _shell: &AppShell,
    overlay: &Entity<BotAttachWebView>,
    fence: ClientCallFence,
    bot_username: String,
    short_name: String,
    op: CloudStorageOp,
    cx: &mut Context<AppShell>,
) {
    let ov_weak = overlay.downgrade();
    cx.spawn(
        async move |weak: WeakEntity<AppShell>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let toast_after: Option<&'static str> = match op {
                CloudStorageOp::Refresh => None,
                CloudStorageOp::Set { key, value } => {
                    let _ = fence
                        .client
                        .set_cloud_storage_item_with_token(
                            &fence.token,
                            fence.client_epoch,
                            &bot_username,
                            &short_name,
                            &key,
                            &value,
                        )
                        .await;
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    Some("CloudStorage Saved")
                }
                CloudStorageOp::Delete { key } => {
                    let _ = fence
                        .client
                        .delete_cloud_storage_item_with_token(
                            &fence.token,
                            fence.client_epoch,
                            &bot_username,
                            &short_name,
                            &key,
                        )
                        .await;
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    Some("CloudStorage Deleted")
                }
            };
            let res = fence
                .client
                .get_cloud_storage_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &bot_username,
                    &short_name,
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(items) = res {
                    let _ = ov_weak.update(cx, |w, w_cx| {
                        w.apply_cloud_storage(items);
                        if let Some(msg) = toast_after {
                            w.status_toast = Some(msg.to_string());
                        }
                        w_cx.notify();
                    });
                }
            });
        },
    )
    .detach();
}

impl AppShell {
    /// Creates a new observed Mini-App `BotAttachWebView` entity for right-sidebar tabs or floating windows.
    pub fn spawn_miniapp_webview_entity(
        &mut self,
        presentation: MiniAppPresentationMode,
        cx: &mut Context<Self>,
    ) -> Entity<BotAttachWebView> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let scope_slug = self.active_account_scope_slug();
        let keep_awake = self.preferences.keep_awake_when_locked;
        let ent = cx.new(|wcx| {
            let mut w = BotAttachWebView::new();
            w.set_palette(pal);
            w.set_language(lang);
            w.set_account_scope_slug(scope_slug);
            w.presentation_mode = presentation;
            w.set_keep_awake_when_locked(keep_awake, wcx);
            w
        });
        let mut prev_miniapp_input: Option<BotWebViewInputTarget> = None;
        let mut prev_miniapp_visible = false;
        cx.observe(
            &ent,
            move |shell: &mut AppShell,
                  ov: Entity<BotAttachWebView>,
                  cx: &mut Context<AppShell>| {
                let (cur_visible, cur_input) = {
                    let w = ov.read(cx);
                    (
                        w.is_open && !shell.miniapps.is_miniapp_minimized,
                        w.focused_input.clone(),
                    )
                };
                if prev_miniapp_visible
                    && prev_miniapp_input.is_some()
                    && (cur_input != prev_miniapp_input || !cur_visible)
                {
                    shell.clear_ime_if_miniapp_unoccluded(cx);
                }
                prev_miniapp_visible = cur_visible;
                prev_miniapp_input = cur_input;
                if ov.read(cx).has_pending_native_focus_claim()
                    && shell.consume_embedded_miniapp_focus_claims(cx)
                {
                    cx.notify();
                }
                shell.drain_miniapp_overlay_actions(&ov, cx);
            },
        )
        .detach();
        ent
    }

    /// Closes and removes a specific Mini-App entity whether hosted in the right sidebar,
    /// a chat-bound floating window, or legacy modal overlay.
    pub fn close_miniapp_entity(
        &mut self,
        overlay: &Entity<BotAttachWebView>,
        cx: &mut Context<Self>,
    ) {
        let target_eid = overlay.entity_id();
        if let Some(inst_id) = self
            .bot_fusion
            .side_panel
            .miniapp_tabs
            .iter()
            .find(|t| t.webview.entity_id() == target_eid)
            .map(|t| t.instance_id.clone())
        {
            self.close_side_panel_miniapp_tab(inst_id, cx);
            return;
        }
        if let Some(inst_id) = self
            .bot_fusion
            .parked_side_panel_miniapp_tabs()
            .into_iter()
            .find(|t| t.webview.entity_id() == target_eid)
            .map(|t| t.instance_id.clone())
        {
            if let Some((_, tab)) = self.bot_fusion.detach_miniapp_tab_any_chat(&inst_id) {
                let queued_cmds = tab.webview.update(cx, |w, wcx| {
                    let queued = w.take_pending_webmcp_commands();
                    w.close();
                    wcx.notify();
                    queued
                });
                self.fail_local_webmcp_waiters_for_commands(
                    &queued_cmds,
                    "Mini App tab was closed before command completed",
                );
            }
            self.sync_floating_counts_to_sidebar(cx);
            self.sync_local_miniapp_bridge_snapshot(cx);
            self.persist_workspace_tab_session_now(cx);
            cx.notify();
            return;
        }
        if let Some(win_id) = self
            .floating_tabs
            .windows
            .iter()
            .find(|fw| {
                matches!(
                    &fw.content,
                    crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(t)
                        if t.webview.entity_id() == target_eid
                )
            })
            .map(|fw| fw.id.clone())
        {
            self.close_floating_window(&win_id, cx);
            return;
        }
        self.miniapps.bump_launch_generation();
        self.miniapps.is_miniapp_minimized = false;
        self.miniapps.floating_pip_status = None;
        let queued_cmds = if self
            .miniapps
            .miniapp_overlay
            .as_ref()
            .is_some_and(|ov| ov.entity_id() == target_eid)
        {
            if let Some(ov) = self.miniapps.miniapp_overlay.take() {
                ov.update(cx, |w, _| {
                    let queued = w.take_pending_webmcp_commands();
                    w.close();
                    queued
                })
            } else {
                Vec::new()
            }
        } else {
            overlay.update(cx, |w, _| {
                let queued = w.take_pending_webmcp_commands();
                w.close();
                queued
            })
        };
        self.fail_local_webmcp_waiters_for_commands(
            &queued_cmds,
            "Mini App overlay was closed before command completed",
        );
        let active_cid = self.stage.read(cx).active_chat_id;
        self.miniapps.miniapp_overlay = self
            .bot_fusion
            .side_panel
            .active_miniapp_tab()
            .map(|t| t.webview.clone())
            .or_else(|| {
                active_cid.and_then(|cid| {
                    self.floating_miniapp_entities_for_chat(cid).into_iter().next()
                })
            });
        self.clear_ime_if_miniapp_unoccluded(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        cx.notify();
    }

    /// Lazily initializes or updates the attached Mini-App WebView overlay entity.
    pub fn ensure_miniapp_overlay(&mut self, cx: &mut Context<Self>) -> Entity<BotAttachWebView> {
        self.occlude_browser_for_overlay(cx);
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let scope_slug = self.active_account_scope_slug();
        let keep_awake = self.preferences.keep_awake_when_locked;
        if let Some(ref existing) = self.miniapps.miniapp_overlay {
            existing.update(cx, |w, wcx| {
                w.set_palette(pal);
                w.set_language(lang);
                w.set_account_scope_slug(scope_slug);
                w.set_keep_awake_when_locked(keep_awake, wcx);
            });
            return existing.clone();
        }
        let ent = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::ModalSheet, cx);
        self.miniapps.miniapp_overlay = Some(ent.clone());
        ent
    }

    /// Lazily initializes or updates the managed bot creation modal entity.
    pub fn ensure_create_bot_box(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<CreateManagedBotBoxPeers> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let detected = self.coding_host.detected_providers.clone();
        let device_id = self.client.device_id();
        let ai_catalog = self.current_ai_model_catalog(cx);
        if !ai_catalog.synced && self.is_authenticated {
            self.refresh_magpie_state(cx);
        }
        let cached_magpie = self.magpie_local.latest_state.clone();
        let cached_server_subs = self.magpie_local.server_subscriptions.clone();
        let cached_local_subs = self
            .magpie_local
            .cached_dtos(cached_magpie.as_ref().map(|s| s.active_provider.as_str()));
        let vis_snap = self.magpie_local.model_visibility.clone();
        let prefs_snap = self.magpie_local.provider_prefs.clone();
        if let Some(ref existing) = self.miniapps.create_bot_box {
            existing.update(cx, |b, _| {
                b.set_palette(pal);
                b.set_language(lang);
                b.set_detected_coding_providers(detected, Some(device_id));
                b.model_picker
                    .sync_visibility_and_prefs(&vis_snap, &prefs_snap);
                b.sync_ai_models(ai_catalog);
                if let Some(ref st) = cached_magpie {
                    b.sync_magpie_catalog(st, &cached_server_subs, &cached_local_subs);
                }
            });
            return existing.clone();
        }
        let ent = cx.new(|_| {
            let mut b = CreateManagedBotBoxPeers::new();
            b.set_palette(pal);
            b.set_language(lang);
            b.set_detected_coding_providers(detected, Some(device_id));
            b.model_picker
                .sync_visibility_and_prefs(&vis_snap, &prefs_snap);
            b.sync_ai_models(ai_catalog);
            if let Some(ref st) = cached_magpie {
                b.sync_magpie_catalog(st, &cached_server_subs, &cached_local_subs);
            }
            b
        });
        let mut prev_state = (false, false, false, false, 0u8);
        cx.observe(
            &ent,
            move |shell: &mut AppShell,
                  box_ent: Entity<CreateManagedBotBoxPeers>,
                  cx: &mut Context<AppShell>| {
                let cur_state = {
                    let b = box_ent.read(cx);
                    (
                        b.is_visible,
                        b.is_ai_mode,
                        b.is_fabushi_mode,
                        b.is_coding_agent_mode,
                        b.active_field,
                    )
                };
                if (prev_state.0 || cur_state.0) && cur_state != prev_state {
                    shell.clear_ime_if_create_bot_box_unoccluded(cx);
                }
                prev_state = cur_state;
                shell.drain_create_bot_box_actions(&box_ent, cx);
            },
        )
        .detach();
        self.miniapps.create_bot_box = Some(ent.clone());
        ent
    }

    /// Opens the natural-language bot and Mini-App creator modal.
    pub fn open_nl_creator_modal(&mut self, cx: &mut Context<Self>) {
        self.occlude_browser_for_overlay(cx);
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.blur_composer_and_cancel_ime(cx);
        let box_ent = self.ensure_create_bot_box(cx);
        box_ent.update(cx, |b, b_cx| {
            b.open_ai_creator();
            b_cx.notify();
        });
        self.enter_compose_or_modal_isolation(cx);
        self.refresh_detected_coding_providers(cx);
        self.main_menu_drawer.update(cx, |m, _| m.close());
        self.sidebar.update(cx, |s, scx| {
            let changed = s.is_account_popover_open || s.search_focused;
            s.is_account_popover_open = false;
            s.search_focused = false;
            if changed {
                scx.notify();
            }
        });
        cx.notify();
    }

    /// Opens the first-class Fabushi Bot creator modal (isolated workspace + Hermes agent).
    pub fn open_fabushi_creator_modal(&mut self, cx: &mut Context<Self>) {
        if !self.require_auth_or_prompt_login(
            "登录后即可创建云端 Fabushi Bot",
            "Sign in to create a Fabushi Bot",
            cx,
        ) {
            return;
        }
        self.occlude_browser_for_overlay(cx);
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.blur_composer_and_cancel_ime(cx);
        let box_ent = self.ensure_create_bot_box(cx);
        box_ent.update(cx, |b, b_cx| {
            b.open_fabushi_creator();
            b_cx.notify();
        });
        self.enter_compose_or_modal_isolation(cx);
        self.refresh_detected_coding_providers(cx);
        if self.magpie_local.latest_state.is_none() && self.is_authenticated {
            self.refresh_magpie_state(cx);
        }
        self.main_menu_drawer.update(cx, |m, _| m.close());
        self.sidebar.update(cx, |s, scx| {
            let changed = s.is_account_popover_open || s.search_focused;
            s.is_account_popover_open = false;
            s.search_focused = false;
            if changed {
                scx.notify();
            }
        });
        cx.notify();
    }

    /// Opens the Local Coding Agent Bot creator modal and triggers provider detection.
    pub fn open_coding_agent_creator_modal(&mut self, cx: &mut Context<Self>) {
        self.occlude_browser_for_overlay(cx);
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.blur_composer_and_cancel_ime(cx);
        let box_ent = self.ensure_create_bot_box(cx);
        box_ent.update(cx, |b, b_cx| {
            b.open_coding_agent_creator();
            b_cx.notify();
        });
        self.enter_compose_or_modal_isolation(cx);
        self.refresh_detected_coding_providers(cx);
        self.main_menu_drawer.update(cx, |m, _| m.close());
        self.sidebar.update(cx, |s, scx| {
            let changed = s.is_account_popover_open || s.search_focused;
            s.is_account_popover_open = false;
            s.search_focused = false;
            if changed {
                scx.notify();
            }
        });
        cx.notify();
    }

    /// Consumes pending submissions or close requests from the bot creation modal.
    pub fn drain_create_bot_box_actions(
        &mut self,
        box_ent: &Entity<CreateManagedBotBoxPeers>,
        cx: &mut Context<Self>,
    ) {
        let (
            fabushi_req,
            template_skills,
            nl_prompt,
            creds,
            closed,
            open_providers,
            recovery_action,
            open_manage_bot_id,
            av_shape,
            av_color,
        ) = box_ent.update(cx, |b, _| {
            let (av_shape, av_color) = b.effective_avatar_choice();
            (
                b.take_submit_fabushi(),
                b.take_selected_template_skills(),
                b.take_submit_nl(),
                b.take_submit_credentials(),
                b.take_close(),
                b.take_open_providers_settings(),
                b.take_provider_recovery_action(),
                b.take_open_manage_bot_id(),
                av_shape,
                av_color,
            )
        });
        if let Some(manage_bid) = open_manage_bot_id {
            self.clear_ime_if_create_bot_box_unoccluded(cx);
            self.miniapps.create_bot_box = None;
            if !self.is_compose_or_creation_modal_active(cx) {
                self.exit_compose_or_modal_isolation(true, cx);
            }
            self.open_bot_developer_console(manage_bid, cx);
            cx.notify();
            return;
        }
        if let Some(act) = recovery_action {
            use crate::components::openbot_model_picker::OpenBotModelPickerAction;
            match act {
                OpenBotModelPickerAction::ReauthenticateProvider {
                    provider_id,
                    kind_hint,
                } => {
                    self.reauthenticate_provider_or_subscription(provider_id, kind_hint, cx);
                }
                OpenBotModelPickerAction::CancelReauthenticate => {
                    self.cancel_provider_reauth(cx);
                }
                OpenBotModelPickerAction::RefreshAndActivateProvider(pid) => {
                    self.refresh_and_activate_provider(pid, None, cx);
                }
                OpenBotModelPickerAction::RefreshAllProviders => {
                    self.run_magpie_subscription_scan(cx);
                }
                OpenBotModelPickerAction::InspectProviderSettings(pid) => {
                    self.clear_ime_if_create_bot_box_unoccluded(cx);
                    self.miniapps.create_bot_box = None;
                    if !self.is_compose_or_creation_modal_active(cx) {
                        self.exit_compose_or_modal_isolation(true, cx);
                    }
                    self.open_ai_provider_for_recovery(pid, cx);
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if open_providers {
            self.clear_ime_if_create_bot_box_unoccluded(cx);
            self.miniapps.create_bot_box = None;
            if !self.is_compose_or_creation_modal_active(cx) {
                self.exit_compose_or_modal_isolation(true, cx);
            }
            self.open_ai_providers_settings(cx);
            cx.notify();
            return;
        }
        if closed {
            self.clear_ime_if_create_bot_box_unoccluded(cx);
            self.miniapps.create_bot_box = None;
            if !self.is_compose_or_creation_modal_active(cx) {
                self.exit_compose_or_modal_isolation(true, cx);
            }
            cx.notify();
            return;
        }
        if !self.is_authenticated
            || self.session_sync.session_token.is_none()
            || self.session_sync.user_id.is_none()
        {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let origin_box_id = box_ent.entity_id();
        if let Some(req) = fabushi_req {
            let box_weak = box_ent.downgrade();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let res = fence
                    .client
                    .create_fabushi_bot_with_token(&fence.token, fence.client_epoch, &req)
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    let modal_still_open =
                        shell.miniapps.create_bot_box.as_ref().is_some_and(|b| {
                            b.entity_id() == origin_box_id && b.read(cx).is_visible
                        });
                    match res {
                        Ok(mut created) => {
                            shell.reconcile_bot_avatar_after_save(
                                &mut created.bot,
                                req.avatar_shape.as_deref(),
                                req.avatar_color.as_deref(),
                            );
                            let is_coding_bot = created.bot.coding_agent.is_some();
                            upsert_fabushi_bot_summary(shell, created.bot.clone());
                            shell.provision_openbot_agent_for_fabushi(
                                &created.bot,
                                &template_skills,
                            );
                            let lang = shell.active_lang_id();
                            let toast_msg = format!(
                                "{} @{}",
                                if is_coding_bot {
                                    tr_str(lang, "已创建编程智能体", "Created Coding Agent Bot")
                                } else {
                                    tr_str(lang, "已创建 Fabushi 智能体", "Created Fabushi Bot")
                                },
                                created.bot.agent_id
                            );
                            let cid = created.companion_chat_id.max(0) as u64;
                            shell.sync_fabushi_bots_to_views(cx);
                            shell.refresh_chats(cx);
                            shell.refresh_miniapps_catalog(None, cx);
                            if modal_still_open {
                                shell.clear_ime_if_create_bot_box_unoccluded(cx);
                                shell.miniapps.create_bot_box = None;
                                if cid > 0 {
                                    shell.open_or_select_chat(
                                        cid,
                                        Some(created.bot.display_name.clone()),
                                        true,
                                        cx,
                                    );
                                    shell.sync_fabushi_bots_to_views(cx);
                                    shell.finish_compose_isolation_for_switched_chat(cid, cx);
                                    shell.show_chat_toast(cid, toast_msg, 2800, cx);
                                } else {
                                    if !shell.is_compose_or_creation_modal_active(cx) {
                                        shell.exit_compose_or_modal_isolation(true, cx);
                                    }
                                    shell.show_non_chat_toast(toast_msg, 2800, cx);
                                }
                            } else {
                                shell.show_non_chat_toast(toast_msg, 2800, cx);
                            }
                        }
                        Err(e) => {
                            if modal_still_open {
                                set_bot_box_error(&box_weak, e, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if let Some(prompt) = nl_prompt {
            let box_weak = box_ent.downgrade();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let res = fence
                    .client
                    .create_from_natural_language_with_avatar_with_token(
                        &fence.token,
                        fence.client_epoch,
                        &prompt,
                        av_shape.clone(),
                        av_color.clone(),
                    )
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    let modal_still_open =
                        shell.miniapps.create_bot_box.as_ref().is_some_and(|b| {
                            b.entity_id() == origin_box_id && b.read(cx).is_visible
                        });
                    match res {
                        Ok(created) => {
                            let summary = fabushi_summary_from_bot_registry(
                                &created.bot,
                                (created.companion_chat_id > 0)
                                    .then_some(created.companion_chat_id),
                                av_shape.as_deref(),
                                av_color.as_deref(),
                            );
                            upsert_fabushi_bot_summary(shell, summary);
                            shell.sync_fabushi_bots_to_views(cx);
                            let lang = shell.active_lang_id();
                            let toast_msg = format!(
                                "{} @{}",
                                tr_str(lang, "已创建 AI 机器人与小程序", "Created Bot & Mini App"),
                                created.bot.username
                            );
                            let cid = created.companion_chat_id.max(0) as u64;
                            shell.refresh_chats(cx);
                            shell.refresh_miniapps_catalog(None, cx);
                            if modal_still_open {
                                shell.clear_ime_if_create_bot_box_unoccluded(cx);
                                shell.miniapps.create_bot_box = None;
                                if cid > 0 {
                                    shell.open_or_select_chat(
                                        cid,
                                        Some(created.bot.display_name.clone()),
                                        true,
                                        cx,
                                    );
                                    shell.sync_fabushi_bots_to_views(cx);
                                    shell.finish_compose_isolation_for_switched_chat(cid, cx);
                                    shell.show_chat_toast(cid, toast_msg, 2800, cx);
                                } else {
                                    if !shell.is_compose_or_creation_modal_active(cx) {
                                        shell.exit_compose_or_modal_isolation(true, cx);
                                    }
                                    shell.show_non_chat_toast(toast_msg, 2800, cx);
                                }
                                if let Some(app_entry) = created.app {
                                    shell.launch_miniapp(
                                        &app_entry.bot_username,
                                        &app_entry.short_name,
                                        if cid > 0 { Some(cid) } else { None },
                                        MiniAppLaunchMode::DirectLink,
                                        None,
                                        cx,
                                    );
                                }
                            } else {
                                shell.show_non_chat_toast(toast_msg, 2800, cx);
                            }
                        }
                        Err(e) => {
                            if modal_still_open {
                                set_bot_box_error(&box_weak, e, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if let Some((name, username, _token, _is_biz)) = creds {
            let box_weak = box_ent.downgrade();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let req = CreateBotRequest {
                    display_name: name,
                    username,
                    description: String::new(),
                    about: String::new(),
                    ai_persona: String::new(),
                    menu_button_text: None,
                    menu_button_url: None,
                    allow_attach_menu: true,
                    attach_peer_types: vec![
                        "users".to_string(),
                        "bots".to_string(),
                        "groups".to_string(),
                    ],
                    commands: Vec::new(),
                    avatar_shape: av_shape.clone(),
                    avatar_color: av_color.clone(),
                    ..Default::default()
                };
                let res = fence
                    .client
                    .create_bot_with_token(&fence.token, fence.client_epoch, &req)
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    let modal_still_open =
                        shell.miniapps.create_bot_box.as_ref().is_some_and(|b| {
                            b.entity_id() == origin_box_id && b.read(cx).is_visible
                        });
                    match res {
                        Ok(created) => {
                            let summary = fabushi_summary_from_bot_registry(
                                &created.bot,
                                created.companion_chat_id,
                                av_shape.as_deref(),
                                av_color.as_deref(),
                            );
                            upsert_fabushi_bot_summary(shell, summary);
                            shell.sync_fabushi_bots_to_views(cx);
                            let lang = shell.active_lang_id();
                            let toast_msg = format!(
                                "{} @{}",
                                tr_str(lang, "已创建机器人", "Bot Created"),
                                created.bot.username
                            );
                            shell.refresh_chats(cx);
                            shell.refresh_miniapps_catalog(None, cx);
                            if modal_still_open {
                                if !created.bot_token.trim().is_empty() {
                                    let bid_u64 = created.bot.bot_user_id.max(0) as u64;
                                    let uname = created.bot.username.clone();
                                    let tok = created.bot_token.clone();
                                    let _ = box_weak.update(cx, |bx, bcx| {
                                        bx.set_created_bot_token_banner(bid_u64, uname, tok);
                                        bcx.notify();
                                    });
                                }
                                if let Some(cid) = created.companion_chat_id.filter(|&id| id > 0) {
                                    shell.clear_ime_if_create_bot_box_unoccluded(cx);
                                    shell.miniapps.create_bot_box = None;
                                    shell.open_or_select_chat(
                                        cid as u64,
                                        Some(created.bot.display_name.clone()),
                                        true,
                                        cx,
                                    );
                                    shell.sync_fabushi_bots_to_views(cx);
                                    shell
                                        .finish_compose_isolation_for_switched_chat(cid as u64, cx);
                                    shell.show_chat_toast(cid as u64, toast_msg, 2600, cx);
                                } else {
                                    shell.show_non_chat_toast(toast_msg, 2600, cx);
                                }
                            } else {
                                shell.show_non_chat_toast(toast_msg, 2600, cx);
                            }
                        }
                        Err(e) => {
                            if modal_still_open {
                                set_bot_box_error(&box_weak, e, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Processes pending WebView actions emitted by the active Mini-App overlay.
    pub fn drain_miniapp_overlay_actions(
        &mut self,
        overlay: &Entity<BotAttachWebView>,
        cx: &mut Context<Self>,
    ) {
        let actions = overlay.update(cx, |w, _| w.take_pending_actions());
        if actions.is_empty() {
            return;
        }
        let lang = self.active_lang_id().to_string();
        let fence = self.capture_client_fence();
        for act in actions {
            match act {
                BotWebViewPendingAction::Close => {
                    if self
                        .overlays
                        .floating_dock
                        .game_webview
                        .as_ref()
                        .is_some_and(|w| w.entity_id() == overlay.entity_id())
                    {
                        self.floating_dock_close_session(cx);
                        continue;
                    }
                    let (closed_bot, closed_short, closed_chat, closed_bot_uid, closed_snap) = {
                        let w = overlay.read(cx);
                        (
                            w.bot_username.trim_start_matches('@').to_string(),
                            w.current_short_name(),
                            w.target_chat_i64().unwrap_or(0),
                            w.bot_id as i64,
                            w.last_webmcp_state_summary.clone(),
                        )
                    };
                    self.close_miniapp_entity(overlay, cx);
                    let remaining_entities = self.all_miniapp_entities();
                    let still_has_same_app = !closed_bot.is_empty()
                        && !closed_short.is_empty()
                        && remaining_entities.iter().any(|ov| {
                            let w = ov.read(cx);
                            w.bot_username
                                .trim_start_matches('@')
                                .eq_ignore_ascii_case(&closed_bot)
                                && w.current_short_name().eq_ignore_ascii_case(&closed_short)
                        });
                    if !closed_bot.is_empty() && !closed_short.is_empty() && !still_has_same_app {
                        let key = miniapp_cache_key(&closed_bot, &closed_short);
                        if let Some(takeover_tx) = self.miniapps.local_takeover_waiters.remove(&key)
                        {
                            let _ = takeover_tx.send(MiniAppTakeoverEvent {
                                bot_username: closed_bot,
                                short_name: closed_short,
                                chat_id: closed_chat,
                                bot_user_id: closed_bot_uid,
                                mode: MiniAppControlMode::Idle,
                                user_note: Some("Mini App closed by user".to_string()),
                                state_snapshot: closed_snap,
                            });
                        }
                    }
                    if remaining_entities.is_empty() {
                        for (req_id, waiter) in self.miniapps.local_webmcp_waiters.drain() {
                            let _ = waiter.send(MiniAppWebMcpResponse {
                                request_id: req_id,
                                ok: false,
                                error: Some("Mini App overlay was closed by user".to_string()),
                                ..Default::default()
                            });
                        }
                    }
                    self.sync_local_miniapp_bridge_snapshot(cx);
                }
                BotWebViewPendingAction::Minimize => {
                    if self
                        .overlays
                        .floating_dock
                        .game_webview
                        .as_ref()
                        .is_some_and(|w| w.entity_id() == overlay.entity_id())
                    {
                        self.floating_dock_collapse_to_edge(cx);
                        continue;
                    }
                    let mode = overlay.read(cx).presentation_mode;
                    match mode {
                        MiniAppPresentationMode::FloatingWindow => {
                            let target_eid = overlay.entity_id();
                            if let Some(win_id) = self
                                .floating_tabs
                                .windows
                                .iter()
                                .find(|fw| {
                                    matches!(
                                        &fw.content,
                                        crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(t)
                                            if t.webview.entity_id() == target_eid
                                    )
                                })
                                .map(|fw| fw.id.clone())
                            {
                                self.floating_tabs.toggle_collapsed(&win_id);
                                self.hide_floating_window_native_view(&win_id, cx);
                            }
                            cx.notify();
                        }
                        MiniAppPresentationMode::SidePanel => {
                            overlay.update(cx, |w, wcx| {
                                w.focused_input = None;
                                wcx.notify();
                            });
                            cx.notify();
                        }
                        MiniAppPresentationMode::ModalSheet => {
                            self.miniapps.is_miniapp_minimized = true;
                            overlay.update(cx, |w, wcx| {
                                w.minimize();
                                w.focused_input = None;
                                wcx.notify();
                            });
                            self.clear_ime_if_miniapp_unoccluded(cx);
                            cx.notify();
                        }
                    }
                }
                BotWebViewPendingAction::Reload {
                    bot_username,
                    short_name,
                    chat_id,
                    custom_url,
                } => {
                    self.reload_miniapp_with_url(
                        &bot_username,
                        &short_name,
                        chat_id.filter(|&id| id > 0).map(|id| id as u64),
                        MiniAppLaunchMode::DirectLink,
                        None,
                        custom_url,
                        cx,
                    );
                }
                BotWebViewPendingAction::AcceptDisclaimer {
                    bot_username,
                    short_name,
                    allow_write_access,
                } => {
                    let Some(fence) = fence.clone() else {
                        continue;
                    };
                    let lang_c = lang.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let res = fence
                            .client
                            .install_mini_app_with_token(
                                &fence.token,
                                fence.client_epoch,
                                &bot_username,
                                &short_name,
                                allow_write_access,
                            )
                            .await;
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            if let Ok(r) = res {
                                if let Some(toast) = r.toast {
                                    shell.show_non_chat_toast(toast, 2200, cx);
                                } else {
                                    shell.show_non_chat_toast(
                                        tr_str(
                                            &lang_c,
                                            "已授权并添加到附件菜单",
                                            "Authorized and added to attach menu",
                                        ),
                                        2200,
                                        cx,
                                    );
                                }
                                shell.refresh_miniapps_catalog(None, cx);
                            }
                        });
                    })
                    .detach();
                }
                BotWebViewPendingAction::AllowBotSendMessage {
                    bot_id,
                    bot_username,
                    app_id,
                    app_title: _,
                } => {
                    let Some(fence) = fence.clone() else {
                        continue;
                    };
                    let ov_weak = overlay.downgrade();
                    let lang_c = lang.clone();
                    let resolved_id_hint = if bot_id > 0 {
                        bot_id
                    } else {
                        self.miniapps
                            .bot_profiles_cache
                            .get(
                                &bot_username
                                    .trim()
                                    .trim_start_matches('@')
                                    .to_ascii_lowercase(),
                            )
                            .map(|p| p.bot.bot_user_id.max(0) as u64)
                            .unwrap_or(0)
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let mut target_bot_id = resolved_id_hint;
                        if target_bot_id == 0 && !bot_username.trim().is_empty() {
                            if let Ok(prof) = fence
                                .client
                                .get_bot_public_profile_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    &bot_username,
                                )
                                .await
                            {
                                target_bot_id = prof.bot.bot_user_id.max(0) as u64;
                            }
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                        }
                        if target_bot_id == 0 {
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return;
                                }
                                let _ = ov_weak.update(cx, |w, w_cx| {
                                    w.resolve_write_access(false);
                                    w_cx.notify();
                                });
                                shell.show_non_chat_toast(
                                    tr_str(
                                        &lang_c,
                                        "无法解析机器人 ID",
                                        "Unable to resolve bot id",
                                    ),
                                    2200,
                                    cx,
                                );
                            });
                            return;
                        }
                        let req = AllowSendMessageRequest {
                            app_id,
                            web_app_name: None,
                            from_attachment_menu: false,
                        };
                        let res = fence
                            .client
                            .allow_bot_send_message_with_token(
                                &fence.token,
                                fence.client_epoch,
                                target_bot_id,
                                &req,
                            )
                            .await;
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            match res {
                                Ok(resp) => {
                                    let _ = ov_weak.update(cx, |w, w_cx| {
                                        w.resolve_write_access(true);
                                        w_cx.notify();
                                    });
                                    let k = bot_username
                                        .trim()
                                        .trim_start_matches('@')
                                        .to_ascii_lowercase();
                                    if let Some(prof) =
                                        shell.miniapps.bot_profiles_cache.get_mut(&k)
                                    {
                                        prof.allows_write_to_pm = true;
                                        prof.bot.allows_write_to_pm = true;
                                    }
                                    shell.refresh_chats(cx);
                                    shell.refresh_recent_miniapps(cx);
                                    if resp.chat_id > 0
                                        && shell.stage.read(cx).active_chat_id
                                            == Some(resp.chat_id as u64)
                                    {
                                        shell.load_historical_messages(resp.chat_id as u64, cx);
                                    }
                                    shell.show_non_chat_toast(
                                        if !resp.service_text.trim().is_empty() {
                                            resp.service_text
                                        } else {
                                            tr_str(
                                                &lang_c,
                                                "已允许此机器人向您发送消息",
                                                "Bot is now allowed to message you",
                                            )
                                            .to_string()
                                        },
                                        2400,
                                        cx,
                                    );
                                }
                                Err(e) => {
                                    let _ = ov_weak.update(cx, |w, w_cx| {
                                        w.resolve_write_access(false);
                                        w_cx.notify();
                                    });
                                    shell.show_non_chat_toast(
                                        format!("Allow write access failed: {}", e),
                                        2400,
                                        cx,
                                    );
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                BotWebViewPendingAction::OpenBotProfile(bot_un) => {
                    let is_modal_sheet =
                        overlay.read(cx).presentation_mode == MiniAppPresentationMode::ModalSheet;
                    if is_modal_sheet {
                        self.miniapps.is_miniapp_minimized = true;
                    }
                    overlay.update(cx, |w, wcx| {
                        if is_modal_sheet {
                            w.minimize();
                        }
                        w.focused_input = None;
                        wcx.notify();
                    });
                    self.clear_ime_if_miniapp_unoccluded(cx);
                    self.open_bot_profile_popup(&bot_un, cx);
                    self.reconcile_chat_scoped_toasts(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::OpenMiniAppTos => {
                    self.occlude_browser_for_overlay(cx);
                    self.prepare_for_lower_z_overlay_open(cx);
                    let is_modal_sheet =
                        overlay.read(cx).presentation_mode == MiniAppPresentationMode::ModalSheet;
                    if is_modal_sheet {
                        self.miniapps.is_miniapp_minimized = true;
                    }
                    overlay.update(cx, |w, wcx| {
                        if is_modal_sheet {
                            w.minimize();
                        }
                        w.focused_input = None;
                        wcx.notify();
                    });
                    self.miniapps.miniapp_tos_modal_open = true;
                    self.reconcile_chat_scoped_toasts(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::OpenTelegramLink(raw_link) => {
                    if self.try_handle_or_swallow_apple_deep_link(&raw_link, false, cx) {
                        continue;
                    }
                    let active_chat = resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    );
                    if parse_miniapp_uri(&raw_link).is_some() {
                        let _ = self.launch_miniapp_from_uri(
                            &raw_link,
                            active_chat,
                            MiniAppLaunchMode::DirectLink,
                            cx,
                        );
                    } else {
                        let clean = raw_link
                            .trim()
                            .trim_start_matches("https://connect.ombhrum.com/miniapps/")
                            .trim_start_matches("http://connect.ombhrum.com/miniapps/")
                            .trim_start_matches("https://connect.ombhrum.com/")
                            .trim_start_matches("http://connect.ombhrum.com/")
                            .trim_start_matches("https://t.me/")
                            .trim_start_matches("http://t.me/")
                            .trim_start_matches("tg://resolve?domain=")
                            .trim_start_matches('/')
                            .split(['?', '/'])
                            .next()
                            .unwrap_or("")
                            .trim_start_matches('@')
                            .to_string();
                        if !clean.is_empty() {
                            let is_modal_sheet = overlay.read(cx).presentation_mode
                                == MiniAppPresentationMode::ModalSheet;
                            if is_modal_sheet {
                                self.miniapps.is_miniapp_minimized = true;
                            }
                            overlay.update(cx, |w, wcx| {
                                if is_modal_sheet {
                                    w.minimize();
                                }
                                w.focused_input = None;
                                wcx.notify();
                            });
                            self.clear_ime_if_miniapp_unoccluded(cx);
                            self.open_bot_profile_popup(&clean, cx);
                            self.reconcile_chat_scoped_toasts(cx);
                            cx.notify();
                        }
                    }
                }
                BotWebViewPendingAction::OpenCompanionChat {
                    companion_chat_id,
                    bot_username,
                } => {
                    let is_modal_sheet =
                        overlay.read(cx).presentation_mode == MiniAppPresentationMode::ModalSheet;
                    if is_modal_sheet {
                        self.miniapps.is_miniapp_minimized = true;
                    }
                    overlay.update(cx, |w, wcx| {
                        if is_modal_sheet {
                            w.minimize();
                        }
                        w.focused_input = None;
                        wcx.notify();
                    });
                    self.clear_ime_if_miniapp_unoccluded(cx);
                    if companion_chat_id > 0 {
                        self.open_or_select_chat(
                            companion_chat_id as u64,
                            Some(bot_username.clone()),
                            true,
                            cx,
                        );
                    } else if !bot_username.trim().is_empty() {
                        self.open_bot_chat_by_username(&bot_username, cx);
                    }
                    self.reconcile_chat_scoped_toasts(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::OpenInBrowser { path } => {
                    if self.try_handle_or_swallow_apple_deep_link(&path, false, cx) {
                        continue;
                    }
                    let base = self.client.config.server_url.trim_end_matches('/');
                    let full_url = if path.starts_with("http://") || path.starts_with("https://") {
                        path
                    } else if path.starts_with('/') {
                        format!("{base}{path}")
                    } else {
                        format!("{base}/{path}")
                    };
                    match crate::views::app_shell::provider_reauth::validate_external_browser_url(
                        &full_url,
                    ) {
                        Ok(validated) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(validated.clone()));
                            let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&validated);
                            self.show_toast(
                                format!(
                                    "{}: {}",
                                    tr_str(
                                        &lang,
                                        "已在浏览器打开/复制链接",
                                        "Opened / Copied URL"
                                    ),
                                    validated
                                ),
                                2600,
                                cx,
                            );
                        }
                        Err(_) => {
                            self.show_toast(
                                tr_str(
                                    &lang,
                                    "已拦截不安全的外部链接",
                                    "Blocked unsafe external URL",
                                )
                                .to_string(),
                                2600,
                                cx,
                            );
                        }
                    }
                }
                BotWebViewPendingAction::UninstallApp {
                    bot_username,
                    short_name,
                } => {
                    let active_fapp_id = {
                        let r = overlay.read(cx);
                        r.active_fapp_id.clone().or_else(|| {
                            self.miniapps
                                .fapp_installed_records
                                .iter()
                                .find(|rec| {
                                    crate::components::bots::fapp_host::fapp_record_matches_miniapp(
                                        rec,
                                        &bot_username,
                                        &short_name,
                                    )
                                })
                                .map(|rec| rec.app_id.clone())
                        })
                    };
                    let was_offline_only = overlay.read(cx).fapp_offline_mode;
                    self.close_miniapp_entity(overlay, cx);
                    if let Some(fapp_id) = active_fapp_id {
                        self.handle_fapp_manage_action(
                            crate::components::bots::fapp_host_ui::FappManageAction::Uninstall {
                                app_id: fapp_id,
                                purge_data: false,
                            },
                            cx,
                        );
                        if was_offline_only {
                            continue;
                        }
                    }
                    let Some(fence) = fence.clone() else {
                        continue;
                    };
                    let lang_c = lang.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let res = fence
                            .client
                            .uninstall_mini_app_with_token(
                                &fence.token,
                                fence.client_epoch,
                                &bot_username,
                                &short_name,
                            )
                            .await;
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            match res {
                                Ok(_) => {
                                    let msg = tr_str(
                                        &lang_c,
                                        "已移出常用",
                                        "Removed from My Apps",
                                    )
                                    .to_string();
                                    shell.show_non_chat_toast(msg, 2200, cx);
                                    shell.refresh_miniapps_catalog(None, cx);
                                }
                                Err(e) => {
                                    let msg = if lang_c.starts_with("zh") {
                                        format!("移出常用失败: {e}")
                                    } else {
                                        format!("Failed to remove from My Apps: {e}")
                                    };
                                    shell.show_non_chat_toast(msg, 2400, cx);
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                BotWebViewPendingAction::SendAppAction {
                    bot_username,
                    short_name,
                    req,
                } => {
                    let Some(fence) = fence.clone() else {
                        continue;
                    };
                    let is_send_data = req.action_type.eq_ignore_ascii_case("send_data");
                    let source_cid = req.chat_id.filter(|&id| id > 0).map(|id| id as u64);
                    let captured_active_chat = resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    );
                    let captured_panel = self.active_panel;
                    let ov_weak = overlay.downgrade();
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
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            match res {
                                Ok(resp) => {
                                    let toast_opt = resp.toast.clone();
                                    let refresh_companion = resp
                                        .companion_chat_id
                                        .filter(|&id| id > 0)
                                        .map(|id| id as u64)
                                        .filter(|_| resp.companion_bot_message.is_some());
                                    let close_after = resp.close_app;
                                    let _ = ov_weak.update(cx, |w, w_cx| {
                                        w.apply_action_response(resp);
                                        w_cx.notify();
                                    });
                                    if close_after {
                                        if let Some(ov_ent) = ov_weak.upgrade() {
                                            shell.close_miniapp_entity(&ov_ent, cx);
                                        }
                                    }
                                    if let Some(ref toast) = toast_opt {
                                        if let Some(cid) = source_cid {
                                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                                shell.show_chat_toast(cid, toast, 2400, cx);
                                            }
                                        } else {
                                            let cur_active = resolve_active_target_chat_id(
                                                shell.stage.read(cx).active_chat_id,
                                                shell.sidebar.read(cx).active_chat_id,
                                            );
                                            let overlay_open = shell
                                                .miniapps
                                                .miniapp_overlay
                                                .as_ref()
                                                .is_some_and(|ov| {
                                                    let w = ov.read(cx);
                                                    w.is_open && !w.is_floating_pip
                                                });
                                            if overlay_open
                                                || (shell.active_panel == captured_panel
                                                    && cur_active == captured_active_chat)
                                            {
                                                shell.show_non_chat_toast(toast, 2400, cx);
                                            }
                                        }
                                    }
                                    if let Some(cid) = refresh_companion {
                                        if shell.stage.read(cx).active_chat_id == Some(cid) {
                                            shell.load_historical_messages(cid, cx);
                                        }
                                        shell.refresh_chats(cx);
                                    }
                                    if is_send_data {
                                        if let Some(scid) = source_cid {
                                            if shell.stage.read(cx).active_chat_id == Some(scid) {
                                                shell.load_historical_messages(scid, cx);
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = ov_weak.update(cx, |w, w_cx| {
                                        w.is_loading = false;
                                        w.status_toast = Some(format!("⚠️ {}", e));
                                        w_cx.notify();
                                    });
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                BotWebViewPendingAction::CloudStorageRefresh {
                    bot_username,
                    short_name,
                } => {
                    if let Some(fence) = fence.clone() {
                        spawn_cloud_storage_op(
                            self,
                            overlay,
                            fence,
                            bot_username,
                            short_name,
                            CloudStorageOp::Refresh,
                            cx,
                        );
                    }
                }
                BotWebViewPendingAction::CloudStorageSet {
                    bot_username,
                    short_name,
                    key,
                    value,
                } => {
                    if let Some(fence) = fence.clone() {
                        spawn_cloud_storage_op(
                            self,
                            overlay,
                            fence,
                            bot_username,
                            short_name,
                            CloudStorageOp::Set { key, value },
                            cx,
                        );
                    }
                }
                BotWebViewPendingAction::CloudStorageDelete {
                    bot_username,
                    short_name,
                    key,
                } => {
                    if let Some(fence) = fence.clone() {
                        spawn_cloud_storage_op(
                            self,
                            overlay,
                            fence,
                            bot_username,
                            short_name,
                            CloudStorageOp::Delete { key },
                            cx,
                        );
                    }
                }
                BotWebViewPendingAction::TakeoverMiniApp => {
                    let (bot_username, short_name, chat_id, bot_user_id, title) = {
                        let w = overlay.read(cx);
                        (
                            w.bot_username.trim_start_matches('@').to_string(),
                            w.current_short_name(),
                            w.target_chat_i64().unwrap_or(0),
                            w.bot_id as i64,
                            w.ui_schema.title.clone(),
                        )
                    };
                    self.prepare_for_miniapp_overlay_open(cx);
                    self.miniapps.is_miniapp_minimized = false;
                    self.miniapps.floating_pip_status =
                        Some(crate::views::app_shell::shell_state::FloatingPipStatus {
                            bot_username: bot_username.clone(),
                            short_name: short_name.clone(),
                            chat_id,
                            bot_user_id: bot_user_id.max(0) as u64,
                            app_title: title,
                            mode: MiniAppControlMode::UserTakeover,
                            status_text: "手动接管中".to_string(),
                            active_tool: None,
                        });
                    if !bot_username.is_empty() && !short_name.is_empty() {
                        self.client
                            .send_miniapp_takeover_state(MiniAppTakeoverEvent {
                                bot_username,
                                short_name,
                                chat_id,
                                bot_user_id,
                                mode: MiniAppControlMode::UserTakeover,
                                user_note: None,
                                state_snapshot: None,
                            });
                    }
                    self.reconcile_chat_scoped_toasts(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::FinishTakeoverAndResumeAi {
                    user_note,
                    state_snapshot,
                } => {
                    let (bot_username, short_name, chat_id, bot_user_id, title, cached_snap) = {
                        let w = overlay.read(cx);
                        (
                            w.bot_username.trim_start_matches('@').to_string(),
                            w.current_short_name(),
                            w.target_chat_i64().unwrap_or(0),
                            w.bot_id as i64,
                            w.ui_schema.title.clone(),
                            w.last_webmcp_state_summary.clone(),
                        )
                    };
                    self.miniapps.floating_pip_status =
                        Some(crate::views::app_shell::shell_state::FloatingPipStatus {
                            bot_username: bot_username.clone(),
                            short_name: short_name.clone(),
                            chat_id,
                            bot_user_id: bot_user_id.max(0) as u64,
                            app_title: title,
                            mode: MiniAppControlMode::AiControlling,
                            status_text: "已交还控制权，等待 AI 继续".to_string(),
                            active_tool: None,
                        });
                    if !bot_username.is_empty() && !short_name.is_empty() {
                        let evt = MiniAppTakeoverEvent {
                            bot_username: bot_username.clone(),
                            short_name: short_name.clone(),
                            chat_id,
                            bot_user_id,
                            mode: MiniAppControlMode::Idle,
                            user_note,
                            state_snapshot: state_snapshot.or(cached_snap),
                        };
                        let key = miniapp_cache_key(&bot_username, &short_name);
                        if let Some(waiter) = self.miniapps.local_takeover_waiters.remove(&key) {
                            let _ = waiter.send(evt.clone());
                        }
                        if self.is_authenticated {
                            self.client.send_miniapp_takeover_state(evt);
                        }
                    }
                    cx.notify();
                }
                BotWebViewPendingAction::SwitchToFloatingPip => {
                    self.miniapps.is_miniapp_minimized = true;
                    overlay.update(cx, |w, wcx| {
                        w.is_floating_pip = true;
                        w.pip_live_preview = true;
                        w.is_open = false;
                        w.focused_input = None;
                        w.set_native_webview_allow_focus(false);
                        wcx.notify();
                    });
                    self.clear_ime_if_miniapp_unoccluded(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::ExpandFromFloatingPip => {
                    self.occlude_browser_for_overlay(cx);
                    self.prepare_for_miniapp_overlay_open(cx);
                    self.miniapps.is_miniapp_minimized = false;
                    overlay.update(cx, |w, wcx| {
                        w.is_floating_pip = false;
                        w.is_open = true;
                        wcx.notify();
                    });
                    self.reconcile_chat_scoped_toasts(cx);
                    cx.notify();
                }
                BotWebViewPendingAction::FloatInActiveChat => {
                    self.float_side_panel_miniapp_entity_in_active_chat(overlay, cx);
                }
                BotWebViewPendingAction::DockToSidePanel => {
                    let target_eid = overlay.entity_id();
                    if let Some(win_id) = self
                        .floating_tabs
                        .windows
                        .iter()
                        .find(|fw| {
                            matches!(
                                &fw.content,
                                crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(t)
                                    if t.webview.entity_id() == target_eid
                            )
                        })
                        .map(|fw| fw.id.clone())
                    {
                        self.dock_floating_window_to_side_panel(&win_id, cx);
                    }
                }
                BotWebViewPendingAction::CapabilitiesSynced(payload) => {
                    let synced_full = self.apply_miniapp_capabilities_sync_throttled(&payload, cx);
                    if synced_full && self.is_authenticated {
                        self.client.send_miniapp_capabilities_sync(payload);
                    }
                }
                BotWebViewPendingAction::WebMcpResponseReady(mut resp) => {
                    if resp.tab_id.is_none() {
                        let resolved_tid = overlay.read(cx).host_tab_id.clone().or_else(|| {
                            let eid = overlay.entity_id();
                            self.bot_fusion
                                .all_side_panel_miniapp_tabs()
                                .into_iter()
                                .find(|t| t.webview.entity_id() == eid)
                                .map(|t| t.instance_id.clone())
                                .or_else(|| {
                                    self.floating_tabs.windows.iter().find_map(|fw| match &fw.content {
                                        crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(t)
                                            if t.webview.entity_id() == eid =>
                                        {
                                            Some(fw.id.clone())
                                        }
                                        _ => None,
                                    })
                                })
                        });
                        resp.tab_id = resolved_tid;
                    }
                    if let Some(waiter) = self.miniapps.local_webmcp_waiters.remove(&resp.request_id)
                    {
                        let resp_ok = resp.ok;
                        let resp_err = resp.error.clone();
                        let resp_status_text = resp
                            .state_summary
                            .as_ref()
                            .and_then(|v| v.get("status_text"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let _ = waiter.send(resp);
                        if self.miniapps.local_webmcp_waiters.is_empty() {
                            let is_user_takeover = self
                                .miniapps
                                .floating_pip_status
                                .as_ref()
                                .is_some_and(|s| {
                                    matches!(
                                        s.mode,
                                        MiniAppControlMode::UserTakeover
                                            | MiniAppControlMode::WaitingForTakeover
                                    )
                                });
                            if !is_user_takeover {
                                let done_status = if let Some(err) =
                                    resp_err.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    format!("操作提示: {err}")
                                } else if let Some(st) = resp_status_text {
                                    st
                                } else if resp_ok {
                                    tr_str(&lang, "已完成 · 可展开查看", "Done · Expand to view")
                                        .to_string()
                                } else {
                                    tr_str(&lang, "已完成 · 可展开查看", "Done · Expand to view")
                                        .to_string()
                                };
                                if let Some(ref mut ps) = self.miniapps.floating_pip_status {
                                    ps.mode = MiniAppControlMode::Idle;
                                    ps.active_tool = None;
                                    ps.status_text = done_status.clone();
                                }
                                overlay.update(cx, |w, wcx| {
                                    w.apply_control_status(
                                        MiniAppControlMode::Idle,
                                        &done_status,
                                        None,
                                    );
                                    wcx.notify();
                                });
                            }
                            cx.notify();
                        }
                    } else {
                        if let Some(ref mut ps) = self.miniapps.floating_pip_status {
                            ps.active_tool = None;
                            if let Some(ref err) = resp.error {
                                let clean = err.trim();
                                if !clean.is_empty() {
                                    ps.status_text = format!("操作提示: {clean}");
                                }
                            } else if let Some(st) = resp
                                .state_summary
                                .as_ref()
                                .and_then(|v| v.get("status_text"))
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                ps.status_text = st.to_string();
                            } else if resp.ok {
                                ps.status_text = "AI 操作已完成，等待下一步指令".to_string();
                            }
                        }
                        if self.is_authenticated {
                            let req_id = resp.request_id.clone();
                            let resp_ok = resp.ok;
                            if !self.client.send_webmcp_result(resp) {
                                eprintln!(
                                    "[webmcp] WARN: Failed to send WsClientFrame::MiniAppWebMcpResult (request_id={}, ok={}; WS outbound unavailable)",
                                    req_id, resp_ok
                                );
                            }
                        }
                        cx.notify();
                    }
                }
                BotWebViewPendingAction::SwitchToOnlineMode {
                    bot_username,
                    short_name,
                    web_url,
                } => {
                    // Open the online Web App Mini App in its own tab without closing the
                    // current offline `.fapp` Plugin tab so both can run side-by-side.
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
                BotWebViewPendingAction::SwitchToOfflineFapp { app_id } => {
                    // Open the offline `.fapp` Plugin in its own tab without closing or
                    // overwriting the current online Mini App tab so both coexist cleanly.
                    let _ = self.launch_installed_fapp_offline(&app_id, cx);
                }
                BotWebViewPendingAction::InstallAndSwitchOfflineFapp { app_id, version } => {
                    // Keep the current online Mini App tab open while installing & opening the
                    // offline `.fapp` Plugin in an independent tab.
                    self.download_and_install_remote_fapp_with_launch(
                        app_id, version, true, true, cx,
                    );
                }
                BotWebViewPendingAction::FappShellAction(action) => {
                    self.handle_fapp_shell_action(action, cx);
                }
            }
        }
    }

    /// Handles inline keyboard button clicks originating from conversation stage messages.
    pub fn handle_stage_bot_button(
        &mut self,
        msg_id: u64,
        btn_type: InlineButtonType,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        match btn_type {
            InlineButtonType::WebApp(url) => {
                if self.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
                    return;
                }
                if !is_safe_inline_external_url(&url) && parse_miniapp_uri(&url).is_none() {
                    self.show_toast(
                        tr_str(lang, "已阻止不安全的链接协议", "Blocked unsafe URL scheme"),
                        2400,
                        cx,
                    );
                    return;
                }
                let sender_uid = self
                    .stage
                    .read(cx)
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .map(|m| m.sender_id)
                    .filter(|&id| id > 0);
                if !self.launch_miniapp_from_webapp_button(
                    &url,
                    active_chat,
                    sender_uid,
                    MiniAppLaunchMode::InlineKeyboard,
                    cx,
                ) {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    self.show_toast(
                        format!(
                            "{}: {}",
                            tr_str(lang, "已复制应用链接", "Copied WebApp URL"),
                            url
                        ),
                        2400,
                        cx,
                    );
                }
            }
            InlineButtonType::Url(url) => {
                if self.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
                    return;
                }
                if !is_safe_inline_external_url(&url) && parse_miniapp_uri(&url).is_none() {
                    self.show_toast(
                        tr_str(lang, "已阻止不安全的链接协议", "Blocked unsafe URL scheme"),
                        2400,
                        cx,
                    );
                    return;
                }
                if url.trim().to_ascii_lowercase().starts_with("tg://") {
                    if self.handle_deep_link(&url, cx) {
                        return;
                    }
                }
                if !self.launch_miniapp_from_uri(
                    &url,
                    active_chat,
                    MiniAppLaunchMode::InlineKeyboard,
                    cx,
                ) {
                    self.open_external_url_with_toast(&url, cx);
                }
            }
            InlineButtonType::SwitchInlineCurrentChat(q) => {
                let sender_uid = self
                    .stage
                    .read(cx)
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .map(|m| m.sender_id as i64)
                    .filter(|&id| id > 0);
                let bot_uname = sender_uid
                    .and_then(|uid| self.resolve_bot_username_by_id(uid))
                    .or_else(|| {
                        active_chat
                            .and_then(|cid| self.session_sync.rich_chats_by_id.get(&cid))
                            .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                            .map(|s| s.trim().trim_start_matches('@').to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| "BotFather".to_string());
                let focus_composer = self.can_focus_chat_composer(cx);
                self.composer.update(cx, |c, c_cx| {
                    c.prefill_inline_bot_query(&bot_uname, &q);
                    c.is_input_focused = focus_composer;
                    c_cx.notify();
                });
                cx.notify();
            }
            InlineButtonType::SwitchInline(q) => {
                let sender_uid = self
                    .stage
                    .read(cx)
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .map(|m| m.sender_id as i64)
                    .filter(|&id| id > 0);
                let bot_uname = sender_uid
                    .and_then(|uid| self.resolve_bot_username_by_id(uid))
                    .or_else(|| {
                        active_chat
                            .and_then(|cid| self.session_sync.rich_chats_by_id.get(&cid))
                            .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                            .map(|s| s.trim().trim_start_matches('@').to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| "BotFather".to_string());
                self.open_modal_dialog(
                    tr_str(lang, "选择对话", "Choose Chat"),
                    ModalDialogKind::ChooseChatForInline {
                        bot_username: bot_uname,
                        query: q,
                    },
                    420.0,
                    460.0,
                    cx,
                );
            }
            InlineButtonType::CopyText(text) => {
                if active_chat.is_some_and(|cid| self.is_chat_no_forwards(cid, cx))
                    || self.stage.read(cx).no_forwards
                {
                    let msg = tr_str(
                        lang,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    );
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(cid, msg, 2400, cx);
                    } else {
                        self.show_toast(msg, 2400, cx);
                    }
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if let Some(cid) = active_chat {
                    self.show_chat_toast(cid, tr_str(lang, "已复制", "Copied"), 2000, cx);
                } else {
                    self.show_toast(tr_str(lang, "已复制", "Copied"), 2000, cx);
                }
            }
            InlineButtonType::LoginUrl {
                url,
                forward_text,
                bot_username,
                request_write_access,
            } => {
                if self.try_handle_or_swallow_apple_deep_link(&url, false, cx) {
                    return;
                }
                let trimmed = url.trim();
                let lower = trimmed.to_ascii_lowercase();
                if !(lower.starts_with("http://") || lower.starts_with("https://"))
                    || !is_safe_inline_external_url(trimmed)
                {
                    self.show_toast(
                        tr_str(lang, "已阻止不安全的登录链接", "Blocked unsafe login URL"),
                        2400,
                        cx,
                    );
                    return;
                }
                self.open_modal_dialog(
                    tr_str(lang, "确认登录外部网站", "Confirm Bot Login URL"),
                    ModalDialogKind::BotLoginUrlConfirm {
                        url: trimmed.to_string(),
                        forward_text,
                        bot_username,
                        request_write_access,
                    },
                    440.0,
                    320.0,
                    cx,
                );
            }
            InlineButtonType::Pay => {
                let (invoice_title, stars_amount) = self
                    .stage
                    .read(cx)
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .and_then(|m| match &m.content {
                        MessageContent::Invoice {
                            title,
                            amount_stars,
                            ..
                        } => Some((title.clone(), *amount_stars)),
                        _ => None,
                    })
                    .unwrap_or_else(|| {
                        (
                            tr_str(lang, "机器人支付账单", "Bot Invoice Payment").to_string(),
                            10,
                        )
                    });
                let balance_stars = self
                    .settings_router
                    .read(cx)
                    .settings_credits
                    .as_ref()
                    .map(|c| c.read(cx).balance_stars)
                    .unwrap_or(0);
                self.open_modal_dialog(
                    tr_str(lang, "确认支付", "Confirm Payment"),
                    ModalDialogKind::SendCredits {
                        invoice_title,
                        stars_amount,
                        balance_stars,
                    },
                    420.0,
                    340.0,
                    cx,
                );
            }
            InlineButtonType::Callback(data) => {
                if self.try_handle_or_swallow_apple_deep_link(&data, true, cx) {
                    return;
                }
                let trimmed = data.trim().to_string();
                if trimmed.is_empty() {
                    return;
                }
                let lower = trimmed.to_ascii_lowercase();
                let is_privileged_hermes_cb = lower == "action_talk_mode"
                    || lower == "talk_mode"
                    || lower.starts_with("talk:")
                    || lower == "action_remote_computer"
                    || lower == "remote_computer"
                    || lower.starts_with("computer:")
                    || lower.starts_with("approval:")
                    || lower.starts_with("hermes:");
                if is_privileged_hermes_cb
                    && self.is_trusted_hermes_message_or_chat(Some(msg_id), active_chat, cx)
                {
                    self.execute_hermes_inline_callback_from_message(Some(msg_id), trimmed, cx);
                    return;
                }
                let Some(cid) = active_chat else {
                    return;
                };
                self.dispatch_real_bot_callback(cid, msg_id, trimmed, cx);
            }
        }
    }

    /// Copies an external URL, opens it in the system browser, and shows a localized toast.
    pub fn open_external_url_with_toast(&mut self, url: &str, cx: &mut Context<Self>) {
        if self.try_handle_or_swallow_apple_deep_link(url, false, cx) {
            return;
        }
        let lang = self.active_lang_id();
        let trimmed = url.trim();
        if trimmed.is_empty() {
            self.show_toast(tr_str(lang, "暂无可用链接", "No URL available"), 2000, cx);
            return;
        }
        if !is_safe_inline_external_url(trimmed) {
            self.show_toast(
                tr_str(lang, "已阻止不安全的链接协议", "Blocked unsafe URL scheme"),
                2400,
                cx,
            );
            return;
        }
        if trimmed.to_ascii_lowercase().starts_with("tg://") {
            if self.handle_deep_link(trimmed, cx) {
                return;
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            match crate::views::app_shell::provider_reauth::validate_external_browser_url(trimmed) {
                Ok(validated) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(validated.clone()));
                    let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&validated);
                    self.show_toast(
                        format!(
                            "{}: {}",
                            tr_str(lang, "已打开链接", "Opened URL"),
                            validated
                        ),
                        2400,
                        cx,
                    );
                }
                Err(_) => {
                    self.show_toast(
                        tr_str(lang, "已阻止不安全的链接", "Blocked unsafe URL"),
                        2400,
                        cx,
                    );
                }
            }
            return;
        }
        if trimmed.chars().any(|c| c.is_control()) {
            self.show_toast(
                tr_str(lang, "已阻止不安全的链接", "Blocked unsafe URL"),
                2400,
                cx,
            );
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(trimmed.to_string()));
        self.show_toast(
            format!("{}: {}", tr_str(lang, "已打开链接", "Opened URL"), trimmed),
            2400,
            cx,
        );
    }

    /// Toggles block/stop state for `bot_id` via `client.set_bot_blocked` and updates all views.
    pub fn toggle_bot_block_status(&mut self, bot_id: u64, cx: &mut Context<Self>) {
        if bot_id == 0 {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let currently_blocked = self
            .miniapps
            .bot_profile_box
            .as_ref()
            .map(|b| b.read(cx))
            .filter(|b| b.profile.bot.bot_user_id == bot_id as i64)
            .map(|b| b.profile.is_blocked)
            .or_else(|| {
                self.miniapps
                    .bot_profiles_cache
                    .values()
                    .find(|p| p.bot.bot_user_id == bot_id as i64)
                    .map(|p| p.is_blocked)
            })
            .unwrap_or_else(|| self.inspector.read(cx).profile.is_blocked);
        let next_blocked = !currently_blocked;

        if let Some(ref bx) = self.miniapps.bot_profile_box {
            bx.update(cx, |b, b_cx| {
                if b.profile.bot.bot_user_id == bot_id as i64 {
                    b.profile.is_blocked = next_blocked;
                    b.profile.bot.is_blocked_by_viewer = next_blocked;
                    b_cx.notify();
                }
            });
        }
        for prof in self.miniapps.bot_profiles_cache.values_mut() {
            if prof.bot.bot_user_id == bot_id as i64 {
                prof.is_blocked = next_blocked;
                prof.bot.is_blocked_by_viewer = next_blocked;
            }
        }
        self.inspector.update(cx, |insp, insp_cx| {
            if insp.profile.bot_id == bot_id {
                insp.profile.is_blocked = next_blocked;
                insp_cx.notify();
            }
        });
        for rc in self.session_sync.rich_chats_by_id.values_mut() {
            if rc.peer_user_id == Some(bot_id) {
                rc.is_blocked = next_blocked;
            }
        }
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let captured_panel = self.active_panel;
        let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
        let origin_chat = active_chat.filter(|&cid| {
            let is_group_or_channel =
                self.session_sync
                    .rich_chats_by_id
                    .get(&cid)
                    .is_some_and(|rc| {
                        rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3)
                    })
                    || self.sidebar.read(cx).group_chat_ids.contains(&cid)
                    || self.sidebar.read(cx).channel_chat_ids.contains(&cid);
            if is_group_or_channel {
                return false;
            }
            self.session_sync
                .rich_chats_by_id
                .get(&cid)
                .is_some_and(|rc| rc.peer_user_id == Some(bot_id))
                || self.session_sync.chat_peer_user_ids.get(&cid).copied() == Some(bot_id)
                || self.miniapps.fabushi_bots.iter().any(|fb| {
                    fb.bot_user_id > 0
                        && fb.bot_user_id as u64 == bot_id
                        && fb.companion_chat_id == Some(cid as i64)
                })
                || self.active_chat_bot_id(cx) == Some(bot_id)
                || self.miniapps.bot_profile_box.as_ref().is_some_and(|b| {
                    let br = b.read(cx);
                    br.profile.bot.bot_user_id == bot_id as i64
                        && br.profile.existing_chat_id == Some(cid as i64)
                })
                || self.miniapps.bot_profiles_cache.values().any(|p| {
                    p.bot.bot_user_id == bot_id as i64 && p.existing_chat_id == Some(cid as i64)
                })
        });
        if let Some(cid) = origin_chat {
            self.stage.update(cx, |st, st_cx| {
                st.is_peer_blocked = next_blocked;
                st_cx.notify();
            });
        }

        let lang_c = self.active_lang_id().to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .set_bot_blocked_with_token(&fence.token, fence.client_epoch, bot_id, next_blocked)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let show_scoped_bot_toast =
                    |shell: &mut Self, msg: String, duration_ms: u64, cx: &mut Context<Self>| {
                        if let Some(cid) = origin_chat {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, msg, duration_ms, cx);
                            }
                        } else {
                            let cur_active = resolve_active_target_chat_id(
                                shell.stage.read(cx).active_chat_id,
                                shell.sidebar.read(cx).active_chat_id,
                            );
                            let cur_plus = shell.sidebar.read(cx).is_plus_menu_open;
                            if shell.active_panel == captured_panel
                                && cur_active == active_chat
                                && cur_plus == captured_plus_open
                            {
                                if let Some(cid) = active_chat {
                                    shell.show_chat_toast(cid, msg, duration_ms, cx);
                                } else {
                                    shell.show_non_chat_toast(msg, duration_ms, cx);
                                }
                            }
                        }
                    };
                match res {
                    Ok(_) => {
                        let msg = if next_blocked {
                            tr_str(&lang_c, "已停用并屏蔽此机器人", "Bot stopped and blocked")
                        } else {
                            tr_str(&lang_c, "已重新启用此机器人", "Bot restarted and unblocked")
                        };
                        show_scoped_bot_toast(shell, msg.to_string(), 2200, cx);
                        shell.refresh_chats(cx);
                        shell.sync_composer_and_inspector_miniapp_state(cx);
                    }
                    Err(e) => {
                        let msg = format!("{}: {}", tr_str(&lang_c, "操作失败", "Failed"), e);
                        show_scoped_bot_toast(shell, msg, 2400, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Processes pending actions emitted by `BotProfileBox`.
    pub fn drain_bot_profile_box_actions(
        &mut self,
        box_entity: &Entity<BotProfileBox>,
        cx: &mut Context<Self>,
    ) {
        let (actions, prof) = box_entity.update(cx, |b, _| (b.take_actions(), b.profile.clone()));
        if actions.is_empty() {
            return;
        }
        let lang = self.active_lang_id();
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        for act in actions {
            match act {
                BotProfileBoxAction::Close => {
                    self.miniapps.bot_profile_box = None;
                }
                BotProfileBoxAction::OpenApp {
                    bot_username,
                    short_name,
                } => {
                    self.miniapps.bot_profile_box = None;
                    let src_cid = prof
                        .existing_chat_id
                        .filter(|&id| id > 0)
                        .map(|id| id as u64)
                        .or(active_chat);
                    self.launch_miniapp(
                        &bot_username,
                        &short_name,
                        src_cid,
                        MiniAppLaunchMode::MainMiniApp,
                        None,
                        cx,
                    );
                }
                BotProfileBoxAction::OpenMessageChat {
                    bot_id,
                    bot_username,
                    display_name,
                    description,
                    existing_chat_id,
                    has_started_chat,
                } => {
                    self.miniapps.bot_profile_box = None;
                    self.open_bot_message_chat_or_prestart(
                        bot_id,
                        &bot_username,
                        &display_name,
                        &description,
                        existing_chat_id,
                        has_started_chat,
                        cx,
                    );
                }
                BotProfileBoxAction::ToggleMute => {
                    if let Some(cid) = prof.existing_chat_id.filter(|&id| id > 0) {
                        let next_muted = !prof.is_muted;
                        box_entity.update(cx, |b, b_cx| {
                            b.profile.is_muted = next_muted;
                            b_cx.notify();
                        });
                        let key = prof
                            .bot
                            .username
                            .trim()
                            .trim_start_matches('@')
                            .to_ascii_lowercase();
                        if let Some(cached) = self.miniapps.bot_profiles_cache.get_mut(&key) {
                            cached.is_muted = next_muted;
                        }
                        if let Some(fence) = self.capture_client_fence() {
                            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                                if !fence.preflight_ui(&weak, app).await {
                                    return;
                                }
                                let _ = fence
                                    .client
                                    .set_chat_muted_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        cid,
                                        next_muted,
                                        None,
                                    )
                                    .await;
                            })
                            .detach();
                        }
                        self.enqueue_localized_toast(
                            if next_muted {
                                "已静音此机器人"
                            } else {
                                "已开启机器人通知"
                            },
                            if next_muted {
                                "Bot notifications muted"
                            } else {
                                "Bot notifications enabled"
                            },
                            1800,
                            cx,
                        );
                    } else {
                        self.enqueue_localized_toast(
                            "请先开始对话以设置通知状态",
                            "Start the bot chat first to toggle notifications",
                            2000,
                            cx,
                        );
                    }
                }
                BotProfileBoxAction::AddToGroup => {
                    self.miniapps.bot_profile_box = None;
                    let title = tr_str(lang, "添加到群组", "Add to Group");
                    self.open_modal_dialog(title, ModalDialogKind::NewGroup, 420.0, 380.0, cx);
                }
                BotProfileBoxAction::SendBotHelp | BotProfileBoxAction::OpenBotSettings => {
                    let cmd = if matches!(act, BotProfileBoxAction::SendBotHelp) {
                        "/help"
                    } else {
                        "/settings"
                    };
                    self.miniapps.bot_profile_box = None;
                    self.open_bot_message_chat_or_prestart(
                        prof.bot.bot_user_id.max(0) as u64,
                        &prof.bot.username,
                        &prof.bot.display_name,
                        &prof.bot.description,
                        prof.existing_chat_id,
                        prof.has_started_chat,
                        cx,
                    );
                    if prof.existing_chat_id.is_some_and(|id| id > 0) {
                        self.append_non_composer_outgoing_text(cmd.to_string(), cx);
                    }
                }
                BotProfileBoxAction::OpenPrivacyPolicy(url) => {
                    self.open_external_url_with_toast(&url, cx);
                }
                BotProfileBoxAction::OpenMiniAppTos => {
                    self.occlude_browser_for_overlay(cx);
                    self.miniapps.miniapp_tos_modal_open = true;
                    self.reconcile_chat_scoped_toasts(cx);
                }
                BotProfileBoxAction::Report => {
                    self.enqueue_localized_toast(
                        "已提交举报，感谢您的反馈",
                        "Report submitted. Thank you for your feedback.",
                        2200,
                        cx,
                    );
                }
                BotProfileBoxAction::ToggleStopAndBlock => {
                    let bot_id = prof.bot.bot_user_id.max(0) as u64;
                    self.toggle_bot_block_status(bot_id, cx);
                }
                BotProfileBoxAction::OpenDeveloperManagement(bot_id) => {
                    self.miniapps.bot_profile_box = None;
                    self.open_bot_developer_console(bot_id, cx);
                }
            }
        }
        cx.notify();
    }
}
