//! `AppShell` hosting, real Human+Bot identity sync, realtime WS event bridging,
//! and cross-app Telegram bridges (`MediaViewer`, DM `open_or_select_chat`, Forward modal,
//! toasts, unread badges) for `CommunityWorkspace`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use fabushi_harness::feed::{FeedAuthorIdentity, FeedAuthorKind, FeedEvent};
use gpui::{
    AnyElement, App, AppContext, AsyncApp, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Styled, WeakEntity, div, px,
};
use gpui_telegram_client::{ClientDomainEvent, TelegramBotSyncInput, TelegramHumanSyncInput};
use gpui_telegram_proto::contracts::CreateChatRequest;

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::community::{
    ActiveCommunityInput, CommunityRoute, CommunityWorkspace, CommunityWorkspaceAction,
    EditorialBotProfile, EditorialFeedDisplayMode, MomentsEntryContext, MomentsFeedTab,
    MomentsIdentityOption, MomentsProfileTab, MomentsSubView, clean_moment_handle,
};
use crate::views::content_hub::{ContentHubInputTarget, MarketplaceNavTab};
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::side_panel::SidePanelPaneKind;
use crate::views::settings::sections::BillingCenterTab;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Lazily initializes `CommunityWorkspace` without switching `active_panel`, attaches the
    /// local `FabushiFeedService`, and starts the silent `FeedEvent` broadcast listener.
    pub fn ensure_community_workspace_background(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<CommunityWorkspace> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let sidebar_w = self.apple_sidebar.read(cx).effective_width();
        let owned_actor_ids = self.collect_shell_owned_community_actor_ids();
        let editorial_bots = self.collect_editorial_bot_profiles();
        let harness = self.ensure_fabushi_harness();
        if let Some(ref driver) = self.bot_browser.desktop_feed_driver {
            harness.bind_desktop_feed_driver(driver);
        }
        let feed_service = Arc::clone(harness.feed_service());

        let cw = if let Some(existing) = self.community_workspace.clone() {
            let needs_attach = existing
                .read(cx)
                .feed_service
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &feed_service));
            existing.update(cx, |w, wcx| {
                w.set_host_sidebar_width(sidebar_w);
                w.set_known_owned_actor_ids(owned_actor_ids);
                w.set_editorial_bot_profiles(editorial_bots, wcx);
                if needs_attach {
                    w.attach_feed_service(Arc::clone(&feed_service), wcx);
                }
            });
            existing
        } else {
            let client = Arc::clone(&self.client);
            let feed_for_init = Arc::clone(&feed_service);
            let created = cx.new(|wcx| {
                let mut w = CommunityWorkspace::new(client, pal, lang, wcx);
                w.set_host_sidebar_width(sidebar_w);
                w.set_known_owned_actor_ids(owned_actor_ids);
                w.set_editorial_bot_profiles(editorial_bots, wcx);
                w.attach_feed_service(feed_for_init, wcx);
                w
            });
            let mut last_input_gen = created.read(cx).active_input_generation();
            cx.observe(&created, move |shell, cw, cx| {
                let (cur_input, cur_gen) = {
                    let r = cw.read(cx);
                    (r.state.active_input, r.active_input_generation())
                };
                if cur_gen != last_input_gen {
                    last_input_gen = cur_gen;
                    let preedit_matches = cur_input != ActiveCommunityInput::None
                        && shell.community_ime_preedit_input_gen == Some(cur_gen);
                    let community_visible = shell.active_panel == ActiveWorkspacePanel::Community
                        || (shell.active_panel == ActiveWorkspacePanel::Chats
                            && shell.is_side_panel_feed_visible(cx));
                    let community_unoccluded =
                        community_visible && !shell.has_community_visual_occlusion_overlay(cx);
                    if cur_input != ActiveCommunityInput::None {
                        if community_unoccluded {
                            if shell.sidebar.read(cx).search_focused {
                                shell.sidebar.update(cx, |sb, scx| {
                                    sb.search_focused = false;
                                    scx.notify();
                                });
                            }
                            if shell.content_hub.read(cx).active_input
                                == ContentHubInputTarget::QuickDrawerSearch
                            {
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.blur_input();
                                    hcx.notify();
                                });
                            }
                            if shell.active_panel == ActiveWorkspacePanel::Chats {
                                shell.bot_fusion.side_panel.new_tab_search_focused = false;
                                shell.bot_fusion.side_panel.browser_address_focused = false;
                                shell.bot_fusion.side_panel.custom_tab_editor_focused = false;
                                shell.composer.update(cx, |c, ccx| {
                                    if c.is_input_focused {
                                        c.is_input_focused = false;
                                        ccx.notify();
                                    }
                                });
                            }
                            if !preedit_matches {
                                shell.clear_all_ime_preedits(cx);
                            }
                            cx.notify();
                        } else {
                            if shell.community_ime_preedit_input_gen.is_some() {
                                shell.ime.clear_preedit();
                                shell.community_ime_preedit_input_gen = None;
                            }
                            cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                            last_input_gen = cw.read(cx).active_input_generation();
                            cx.notify();
                        }
                    } else if shell.community_ime_preedit_input_gen.is_some()
                        || (community_unoccluded
                            && shell.active_panel == ActiveWorkspacePanel::Community
                            && !shell.sidebar.read(cx).search_focused
                            && !shell.content_hub.read(cx).has_focused_input(false))
                    {
                        shell.ime.clear_preedit();
                        shell.community_ime_preedit_input_gen = None;
                        cx.notify();
                    }
                }
                let actions = cw.update(cx, |w, _| w.take_pending_actions());
                for act in actions {
                    shell.handle_community_action(act, cx);
                }
            })
            .detach();
            self.community_workspace = Some(created.clone());
            created
        };

        self.ensure_feed_event_listener(cx);
        cw
    }

    /// Subscribes to `FabushiFeedService::subscribe_events()` once per authenticated session so
    /// autonomous background posts silently refresh the Editorial Feed UI and unread dot
    /// (zero toast spam, zero chat spam).
    pub fn ensure_feed_event_listener(&mut self, cx: &mut Context<Self>) {
        if self.bot_browser.feed_event_listener_running {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let harness = self.ensure_fabushi_harness();
        if let Some(ref driver) = self.bot_browser.desktop_feed_driver {
            harness.bind_desktop_feed_driver(driver);
        }
        let feed_service = Arc::clone(harness.feed_service());
        let mut rx = feed_service.subscribe_events();
        self.bot_browser.feed_event_listener_generation = self
            .bot_browser
            .feed_event_listener_generation
            .wrapping_add(1)
            .max(1);
        self.bot_browser.feed_event_listener_running = true;
        let listener_gen = self.bot_browser.feed_event_listener_generation;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let should_refresh = match rx.recv().await {
                    Ok(
                        FeedEvent::PostsChanged { .. }
                        | FeedEvent::PostDismissed { .. }
                        | FeedEvent::BriefUpdated { .. }
                        | FeedEvent::ScheduleUpdated { .. }
                        | FeedEvent::GenerationStarted { .. }
                        | FeedEvent::GenerationFailed { .. },
                    ) => true,
                    Ok(FeedEvent::TasteUpdated { .. } | FeedEvent::GenerationProgress { .. }) => {
                        false
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if !should_refresh {
                    continue;
                }
                let unread_opt = feed_service
                    .snapshot(1)
                    .ok()
                    .map(|s| s.unread_count.min(u32::MAX as usize) as u32);
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.bot_browser.feed_event_listener_generation != listener_gen
                        {
                            return false;
                        }
                        if let Some(cw) = shell.community_workspace.clone() {
                            cw.update(cx, |w, wcx| w.refresh_editorial_feed(wcx));
                        }
                        if let Some(unread) = unread_opt {
                            shell.set_community_unread_badge(unread, cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = weak.update(app, |shell, _| {
                if shell.bot_browser.feed_event_listener_generation == listener_gen {
                    shell.bot_browser.feed_event_listener_running = false;
                }
            });
        })
        .detach();
    }

    /// Renders the WeChat-Moments-style `动态` pane docked inside the Messages right sidebar,
    /// binding immediately to the active Bot chat's avatar & identity (or Global mode for non-bot chats).
    pub fn render_docked_feed_side_pane(
        &mut self,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cw = self.ensure_community_workspace_background(cx);
        let active_cid = self
            .bot_fusion
            .active_side_panel_chat_id
            .or_else(|| self.stage.read(cx).active_chat_id)
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        let (human, identities) = self.build_moments_identity_catalog(cx);
        let (entry_ctx, bound_bot) = match active_cid {
            Some(cid) => self.resolve_moments_context_for_chat(cid, cx),
            None => (MomentsEntryContext::Global, None),
        };
        let needs_sync = {
            let r = cw.read(cx);
            r.state.editorial.display_mode != EditorialFeedDisplayMode::DockedSidebar
                || r.palette != *pal
                || r.language_id != lang
                || r.state.moments.entry_context != entry_ctx
                || r.state.moments.bound_bot_identity != bound_bot
                || r.state.moments.human_identity.as_ref() != Some(&human)
                || r.state.moments.identities != identities
        };
        if needs_sync {
            let lang_owned = lang.to_string();
            cw.update(cx, |w, wcx| {
                w.set_editorial_display_mode(EditorialFeedDisplayMode::DockedSidebar, wcx);
                w.sync_theme_and_locale(*pal, lang_owned, wcx);
                w.sync_moments_identities_and_context(human, identities, entry_ctx, bound_bot, wcx);
            });
        }
        div()
            .id("openbot-sp-feed-body")
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(cw)
            .into_any_element()
    }

    /// Opens Global Moments (`动态`) from left-sidebar `动态` row / `+` button or far-left rail,
    /// defaulting to the current human user with the `切换身份 ▾` switcher across self and all Bots.
    pub fn open_global_moments_workspace(
        &mut self,
        open_composer: bool,
        cx: &mut Context<Self>,
    ) -> Entity<CommunityWorkspace> {
        let cw = self.open_community_workspace(cx);
        let (human, identities) = self.build_moments_identity_catalog(cx);
        cw.update(cx, |w, wcx| {
            w.sync_moments_identities_and_context(
                human,
                identities,
                MomentsEntryContext::Global,
                None,
                wcx,
            );
            w.open_global_moments_view(open_composer, wcx);
        });
        cw
    }

    /// Builds the live Moments identity catalog `[current human user, ...all Bots]` with exact
    /// sidebar-matching avatars (`render_canonical_bot_avatar` specs & cached user avatar photo).
    pub fn build_moments_identity_catalog(
        &self,
        cx: &App,
    ) -> (MomentsIdentityOption, Vec<MomentsIdentityOption>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let uid = self.session_sync.user_id.unwrap_or(0);
        let display_name = self
            .client
            .local_store
            .get_cached_user_display_name()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let acc = self.nav_rail.read(cx).account_name.clone();
                (!acc.trim().is_empty()).then_some(acc)
            })
            .or_else(|| {
                self.session_sync
                    .username
                    .clone()
                    .filter(|u| !u.trim().is_empty())
            })
            .unwrap_or_else(|| {
                if is_zh {
                    "我".to_string()
                } else {
                    "Me".to_string()
                }
            });
        let human_avatar_url = self
            .session_sync
            .my_avatar_media_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| {
                crate::views::stage::rich_meta::lookup_local_media_path(fid)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| self.client.http_client.media_stream_url(fid))
            });

        let human_handle = self
            .session_sync
            .username
            .as_deref()
            .and_then(clean_moment_handle);
        let human = MomentsIdentityOption {
            actor_id: format!("user:{uid}"),
            actor_kind: FeedAuthorKind::Human,
            display_name,
            handle: human_handle,
            bio: String::new(),
            bot_id: None,
            chat_id: None,
            avatar_seed: format!("user:{uid}"),
            avatar_shape: None,
            avatar_color: Some("#3B82F6".to_string()),
            avatar_url: human_avatar_url,
        };

        let sb = self.sidebar.read(cx);
        let mut identities = vec![human.clone()];
        let mut seen_bot_ids: HashSet<i64> = HashSet::new();

        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id <= 0 || !seen_bot_ids.insert(fb.bot_user_id) {
                continue;
            }
            let chat_id = fb
                .companion_chat_id
                .filter(|&c| c > 0)
                .map(|c| c as u64)
                .or_else(|| {
                    self.session_sync
                        .chat_peer_user_ids
                        .iter()
                        .find(|(_, pid)| **pid == fb.bot_user_id as u64)
                        .map(|(&cid, _)| cid)
                });
            let (seed, shape, color) = self
                .resolve_bot_avatar_spec(
                    chat_id.unwrap_or(fb.bot_user_id as u64),
                    Some(fb.bot_user_id as u64),
                    &sb,
                )
                .unwrap_or_else(|| {
                    let s = if !fb.agent_id.trim().is_empty() {
                        fb.agent_id.clone()
                    } else {
                        format!("bot-{}", fb.bot_user_id)
                    };
                    (s, fb.avatar_shape.clone(), fb.avatar_color.clone())
                });
            let dname = if !fb.display_name.trim().is_empty() {
                fb.display_name.clone()
            } else if !fb.username.trim().is_empty() {
                fb.username.clone()
            } else {
                format!("Bot {}", fb.bot_user_id)
            };
            let handle = clean_moment_handle(&fb.username)
                .or_else(|| clean_moment_handle(&fb.agent_id));
            let bio = if !fb.title.trim().is_empty() {
                fb.title.clone()
            } else {
                fb.description.clone()
            };
            identities.push(MomentsIdentityOption {
                actor_id: format!("bot:{}", fb.bot_user_id),
                actor_kind: FeedAuthorKind::Bot,
                display_name: dname,
                handle,
                bio,
                bot_id: Some(fb.bot_user_id),
                chat_id,
                avatar_seed: seed,
                avatar_shape: (!shape.trim().is_empty()).then_some(shape),
                avatar_color: (!color.trim().is_empty()).then_some(color),
                avatar_url: None,
            });
        }

        for mb in &self.miniapps.my_bots {
            if mb.bot_user_id <= 0 || !seen_bot_ids.insert(mb.bot_user_id) {
                continue;
            }
            let chat_id = self
                .session_sync
                .chat_peer_user_ids
                .iter()
                .find(|(_, pid)| **pid == mb.bot_user_id as u64)
                .map(|(&cid, _)| cid);
            let (seed, shape, color) = self
                .resolve_bot_avatar_spec(
                    chat_id.unwrap_or(mb.bot_user_id as u64),
                    Some(mb.bot_user_id as u64),
                    &sb,
                )
                .unwrap_or_else(|| {
                    (
                        format!("bot-{}", mb.bot_user_id),
                        mb.avatar_shape.clone(),
                        mb.avatar_color.clone(),
                    )
                });
            let dname = if !mb.display_name.trim().is_empty() {
                mb.display_name.clone()
            } else if !mb.username.trim().is_empty() {
                mb.username.clone()
            } else {
                format!("Bot {}", mb.bot_user_id)
            };
            let handle = clean_moment_handle(&mb.username);
            let bio = if !mb.description.trim().is_empty() {
                mb.description.clone()
            } else {
                mb.about.clone()
            };
            identities.push(MomentsIdentityOption {
                actor_id: format!("bot:{}", mb.bot_user_id),
                actor_kind: FeedAuthorKind::Bot,
                display_name: dname,
                handle,
                bio,
                bot_id: Some(mb.bot_user_id),
                chat_id,
                avatar_seed: seed,
                avatar_shape: (!shape.trim().is_empty()).then_some(shape),
                avatar_color: (!color.trim().is_empty()).then_some(color),
                avatar_url: None,
            });
        }

        for d in &sb.dialogs {
            let is_group_or_channel = sb.group_chat_ids.contains(&d.id)
                || sb.channel_chat_ids.contains(&d.id)
                || self
                    .session_sync
                    .rich_chats_by_id
                    .get(&d.id)
                    .is_some_and(|rc| rc.is_group || rc.is_channel);
            if is_group_or_channel || !self.is_chat_bot(d.id, cx) {
                continue;
            }
            let bot_uid = self
                .session_sync
                .rich_chats_by_id
                .get(&d.id)
                .and_then(|rc| rc.peer_user_id)
                .or_else(|| self.session_sync.chat_peer_user_ids.get(&d.id).copied())
                .unwrap_or(d.id) as i64;
            if bot_uid <= 0 || !seen_bot_ids.insert(bot_uid) {
                continue;
            }
            let (seed, shape, color) = self
                .resolve_bot_avatar_spec(d.id, Some(bot_uid as u64), &sb)
                .unwrap_or_else(|| (format!("bot-{bot_uid}"), String::new(), String::new()));
            identities.push(MomentsIdentityOption {
                actor_id: format!("bot:{bot_uid}"),
                actor_kind: FeedAuthorKind::Bot,
                display_name: d.peer_name.clone(),
                handle: None,
                bio: String::new(),
                bot_id: Some(bot_uid),
                chat_id: Some(d.id),
                avatar_seed: seed,
                avatar_shape: (!shape.trim().is_empty()).then_some(shape),
                avatar_color: (!color.trim().is_empty()).then_some(color),
                avatar_url: None,
            });
        }

        (human, identities)
    }

    /// Resolves whether a chat ID is a 1:1 Bot chat (returning `MomentsEntryContext::Bot` and
    /// that bot's exact avatar/identity) or a non-bot chat (`MomentsEntryContext::Global`).
    pub fn resolve_moments_context_for_chat(
        &self,
        chat_id: u64,
        cx: &App,
    ) -> (MomentsEntryContext, Option<MomentsIdentityOption>) {
        let sb = self.sidebar.read(cx);
        let is_group_or_channel = sb.group_chat_ids.contains(&chat_id)
            || sb.channel_chat_ids.contains(&chat_id)
            || self
                .session_sync
                .rich_chats_by_id
                .get(&chat_id)
                .is_some_and(|rc| rc.is_group || rc.is_channel);
        if is_group_or_channel || !self.is_chat_bot(chat_id, cx) {
            return (MomentsEntryContext::Global, None);
        }

        let fb_match = self.miniapps.fabushi_bots.iter().find(|fb| {
            fb.companion_chat_id == Some(chat_id as i64)
                || (fb.bot_user_id > 0 && fb.bot_user_id as u64 == chat_id)
                || self
                    .session_sync
                    .chat_peer_user_ids
                    .get(&chat_id)
                    .is_some_and(|&pid| pid > 0 && fb.bot_user_id == pid as i64)
                || self
                    .session_sync
                    .rich_chats_by_id
                    .get(&chat_id)
                    .and_then(|rc| rc.peer_user_id)
                    .is_some_and(|pid| pid > 0 && fb.bot_user_id == pid as i64)
        });

        let bot_user_id = fb_match
            .map(|fb| fb.bot_user_id)
            .or_else(|| {
                self.session_sync
                    .rich_chats_by_id
                    .get(&chat_id)
                    .and_then(|rc| rc.peer_user_id)
                    .filter(|&u| u > 0)
                    .map(|u| u as i64)
            })
            .or_else(|| {
                self.session_sync
                    .chat_peer_user_ids
                    .get(&chat_id)
                    .copied()
                    .filter(|&u| u > 0)
                    .map(|u| u as i64)
            })
            .unwrap_or(chat_id as i64);

        let mb_match = self
            .miniapps
            .my_bots
            .iter()
            .find(|mb| mb.bot_user_id == bot_user_id);

        let (seed, shape, color) = self
            .resolve_bot_avatar_spec(
                chat_id,
                (bot_user_id > 0).then_some(bot_user_id as u64),
                &sb,
            )
            .unwrap_or_else(|| {
                if let Some(fb) = fb_match {
                    let s = if !fb.agent_id.trim().is_empty() {
                        fb.agent_id.clone()
                    } else {
                        format!("bot-{bot_user_id}")
                    };
                    (s, fb.avatar_shape.clone(), fb.avatar_color.clone())
                } else if let Some(mb) = mb_match {
                    (
                        format!("bot-{bot_user_id}"),
                        mb.avatar_shape.clone(),
                        mb.avatar_color.clone(),
                    )
                } else {
                    (format!("bot-{bot_user_id}"), String::new(), String::new())
                }
            });

        let display_name = fb_match
            .map(|fb| fb.display_name.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                mb_match
                    .map(|mb| mb.display_name.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                sb.dialogs
                    .iter()
                    .find(|d| d.id == chat_id)
                    .map(|d| d.peer_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| format!("Bot {bot_user_id}"));

        let handle = fb_match
            .and_then(|fb| {
                clean_moment_handle(&fb.username).or_else(|| clean_moment_handle(&fb.agent_id))
            })
            .or_else(|| mb_match.and_then(|mb| clean_moment_handle(&mb.username)));

        let bio = fb_match
            .map(|fb| {
                if !fb.title.trim().is_empty() {
                    fb.title.clone()
                } else {
                    fb.description.clone()
                }
            })
            .or_else(|| {
                mb_match.map(|mb| {
                    if !mb.description.trim().is_empty() {
                        mb.description.clone()
                    } else {
                        mb.about.clone()
                    }
                })
            })
            .unwrap_or_default();

        let bot_identity = MomentsIdentityOption {
            actor_id: format!("bot:{bot_user_id}"),
            actor_kind: FeedAuthorKind::Bot,
            display_name,
            handle,
            bio,
            bot_id: Some(bot_user_id),
            chat_id: Some(chat_id),
            avatar_seed: seed,
            avatar_shape: (!shape.trim().is_empty()).then_some(shape),
            avatar_color: (!color.trim().is_empty()).then_some(color),
            avatar_url: None,
        };
        (
            MomentsEntryContext::Bot {
                chat_id,
                bot_user_id,
            },
            Some(bot_identity),
        )
    }

    /// Synchronizes `CommunityWorkspace` Moments context to the specified chat (called whenever
    /// switching chats in the sidebar or opening the right-sidebar `动态` tab).
    pub fn sync_moments_context_for_active_chat(
        &mut self,
        chat_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(cw) = self.community_workspace.clone() else {
            return;
        };
        let (human, identities) = self.build_moments_identity_catalog(cx);
        let (entry_ctx, bound_bot) = match chat_id {
            Some(cid) => self.resolve_moments_context_for_chat(cid, cx),
            None => (MomentsEntryContext::Global, None),
        };
        cw.update(cx, |w, wcx| {
            w.sync_moments_identities_and_context(human, identities, entry_ctx, bound_bot, wcx);
        });
    }

    /// Opens or focuses the standalone Global Moments (`动态`) / Community main-pane panel.
    pub fn open_community_workspace(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<CommunityWorkspace> {
        self.leave_browser_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);
        let was_outside = self.active_panel != ActiveWorkspacePanel::Community;
        if was_outside {
            self.clear_ime_and_blur_content_hub_for_transition(true, cx);
            self.community_ime_preedit_input_gen = None;
        }
        self.active_panel = ActiveWorkspacePanel::Community;
        self.sync_nav_rail_destination_silent(NavDestination::Community, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sidebar.update(cx, |sb, scx| {
            sb.cancel_compose_mode();
            sb.is_account_popover_open = false;
            if sb.search_focused {
                sb.search_focused = false;
            }
            scx.notify();
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        self.composer.update(cx, |c, ccx| {
            let mut changed = false;
            if c.is_input_focused {
                c.is_input_focused = false;
                changed = true;
            }
            if c.ime_machine.is_composing() {
                c.ime_machine.on_ime_cancel();
                c.sync_autocomplete();
                changed = true;
            }
            if c.bot_ac_visible || c.hermes_ac_visible || c.context_ref_hint_open {
                c.bot_ac_visible = false;
                c.bot_ac_matches.clear();
                c.bot_ac_selected = 0;
                c.bot_ac_pinned_by_button = false;
                c.hermes_ac_visible = false;
                c.hermes_ac_matches.clear();
                c.hermes_ac_pinned_by_button = false;
                c.context_ref_hint_open = false;
                c.autocomplete.hide();
                changed = true;
            }
            if changed {
                ccx.notify();
            }
        });
        self.stage.update(cx, |st, st_cx| {
            if st.more_menu_open || st.ttl_submenu_open {
                st.more_menu_open = false;
                st.ttl_submenu_open = false;
                st_cx.notify();
            }
        });

        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let (human, identities) = self.build_moments_identity_catalog(cx);
        let cw = self.ensure_community_workspace_background(cx);
        cw.update(cx, |w, wcx| {
            w.set_editorial_display_mode(EditorialFeedDisplayMode::Standalone, wcx);
            w.sync_theme_and_locale(pal, lang, wcx);
            w.state.editorial.legacy_community_mode = false;
            w.state.route = CommunityRoute::Feed;
            w.state.moments.sub_view = MomentsSubView::Feed;
            w.state.moments.feed_tab = MomentsFeedTab::All;
            w.state.moments.profile_tab = MomentsProfileTab::Posts;
            w.state.moments.editing_bio = false;
            w.state.moments.close_transient_popovers();
            w.sync_moments_identities_and_context(
                human,
                identities,
                MomentsEntryContext::Global,
                None,
                wcx,
            );
            w.refresh_editorial_feed(wcx);
            w.sync_moments_from_server(wcx);
        });

        self.sync_community_identities(cx);
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();
        cw
    }

    pub fn community_workspace(&self) -> Option<&Entity<CommunityWorkspace>> {
        self.community_workspace.as_ref()
    }

    /// Cleanly blurs Community inputs and clears stale IME preedit when navigating away.
    pub fn leave_community_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if self.active_panel == ActiveWorkspacePanel::Community {
            self.ime.clear_preedit();
            self.community_ime_preedit_input_gen = None;
            if let Some(cw) = self.community_workspace.clone() {
                cw.update(cx, |w, wcx| {
                    w.state.active_popover = None;
                    w.blur_active_input(wcx);
                });
            }
        }
    }

    /// Occludes `CommunityWorkspace` when a shell modal/drawer/overlay/popover opens on top of it,
    /// blurring Community inputs and clearing stale IME preedit iff Community or base workspace owns it.
    pub fn occlude_community_for_overlay(&mut self, cx: &mut Context<Self>) {
        if self.active_panel == ActiveWorkspacePanel::Community {
            if self.community_ime_preedit_input_gen.is_some()
                || self.is_base_workspace_unoccluded(cx)
            {
                self.ime.clear_preedit();
            }
            self.community_ime_preedit_input_gen = None;
            if let Some(cw) = self.community_workspace.clone() {
                cw.update(cx, |w, wcx| {
                    w.blur_active_input(wcx);
                });
            }
        }
    }

    /// Updates the `NavDestination::Community` unread badge across AppleAppSidebar, NavRail, Expanded Sidebar & Collapsed Rail.
    pub fn set_community_unread_badge(&mut self, count: u32, cx: &mut Context<Self>) {
        self.nav_rail.update(cx, |r, rcx| {
            r.set_unread(NavDestination::Community, count);
            rcx.notify();
        });
        self.apple_sidebar.update(cx, |sb, scx| {
            if sb.community_unread_count != count {
                sb.set_community_unread(count);
                scx.notify();
            }
        });
        self.sidebar.update(cx, |_, scx| scx.notify());
        cx.notify();
    }

    /// Builds real Human + owned Fabushi/Telegram Bot identity sync payloads from live `AppShell` state.
    pub fn build_community_identity_sync_inputs(
        &self,
        cx: &App,
    ) -> Option<(TelegramHumanSyncInput, Vec<TelegramBotSyncInput>)> {
        let uid = self.session_sync.user_id.filter(|&id| id > 0)?;
        let uid_i64 = uid as i64;
        let username = self
            .session_sync
            .username
            .clone()
            .filter(|u| !u.trim().is_empty());
        let display_name = self
            .client
            .local_store
            .get_cached_user_display_name()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let acc = self.nav_rail.read(cx).account_name.clone();
                (!acc.trim().is_empty()).then_some(acc)
            })
            .or_else(|| username.clone())
            .unwrap_or_else(|| format!("User {uid}"));

        let human = TelegramHumanSyncInput {
            user_id: uid_i64,
            username,
            display_name,
            bio: None,
            avatar_media_id: None,
        };

        let mut seen_bot_ids = HashSet::new();
        let mut owned_bots = Vec::new();
        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id <= 0
                || (fb.owner_user_id != 0 && fb.owner_user_id != uid_i64)
                || !seen_bot_ids.insert(fb.bot_user_id)
            {
                continue;
            }
            let dname = if fb.display_name.trim().is_empty() {
                fb.username.clone()
            } else {
                fb.display_name.clone()
            };
            owned_bots.push(TelegramBotSyncInput {
                bot_user_id: fb.bot_user_id,
                username: fb.username.clone(),
                display_name: dname,
                bio: (!fb.description.trim().is_empty()).then(|| fb.description.clone()),
                avatar_media_id: None,
                avatar_shape: (!fb.avatar_shape.trim().is_empty()).then(|| fb.avatar_shape.clone()),
                avatar_color: (!fb.avatar_color.trim().is_empty()).then(|| fb.avatar_color.clone()),
                bot_model: (!fb.preferred_model.trim().is_empty())
                    .then(|| fb.preferred_model.clone()),
                bot_capabilities: if fb.coding_agent.is_some() {
                    vec!["coding".to_string(), "community".to_string()]
                } else {
                    vec!["ai".to_string(), "community".to_string()]
                },
                bot_persona: (!fb.title.trim().is_empty())
                    .then(|| fb.title.clone())
                    .or_else(|| {
                        (!fb.description.trim().is_empty()).then(|| fb.description.clone())
                    }),
            });
        }
        for mb in &self.miniapps.my_bots {
            if mb.bot_user_id <= 0
                || (mb.owner_user_id != 0 && mb.owner_user_id != uid_i64)
                || !seen_bot_ids.insert(mb.bot_user_id)
            {
                continue;
            }
            let dname = if mb.display_name.trim().is_empty() {
                mb.username.clone()
            } else {
                mb.display_name.clone()
            };
            let bio = (!mb.description.trim().is_empty())
                .then(|| mb.description.clone())
                .or_else(|| (!mb.about.trim().is_empty()).then(|| mb.about.clone()));
            owned_bots.push(TelegramBotSyncInput {
                bot_user_id: mb.bot_user_id,
                username: mb.username.clone(),
                display_name: dname,
                bio,
                avatar_media_id: None,
                avatar_shape: (!mb.avatar_shape.trim().is_empty()).then(|| mb.avatar_shape.clone()),
                avatar_color: (!mb.avatar_color.trim().is_empty()).then(|| mb.avatar_color.clone()),
                bot_model: (!mb.preferred_model.trim().is_empty())
                    .then(|| mb.preferred_model.clone()),
                bot_capabilities: mb.commands.iter().map(|c| c.command.clone()).collect(),
                bot_persona: (!mb.ai_persona.trim().is_empty()).then(|| mb.ai_persona.clone()),
            });
        }

        Some((human, owned_bots))
    }

    /// Collects all synchronously known Community actor IDs owned by the active Telegram user
    /// (`u:{uid}` plus all owned `b:{bot_user_id}` from `fabushi_bots` and `my_bots`).
    pub fn collect_shell_owned_community_actor_ids(&self) -> Vec<String> {
        let Some(uid) = self.session_sync.user_id.filter(|&id| id > 0) else {
            return Vec::new();
        };
        let uid_i64 = uid as i64;
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        let human_id = format!("u:{uid}");
        if seen.insert(human_id.clone()) {
            ids.push(human_id);
        }
        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id > 0 && (fb.owner_user_id == 0 || fb.owner_user_id == uid_i64) {
                let bid = format!("b:{}", fb.bot_user_id);
                if seen.insert(bid.clone()) {
                    ids.push(bid);
                }
            }
        }
        for mb in &self.miniapps.my_bots {
            if mb.bot_user_id > 0 && (mb.owner_user_id == 0 || mb.owner_user_id == uid_i64) {
                let bid = format!("b:{}", mb.bot_user_id);
                if seen.insert(bid.clone()) {
                    ids.push(bid);
                }
            }
        }
        ids
    }

    /// Returns `true` if `actor_id` belongs to the active Telegram user's Human identity
    /// or any synchronously known owned Fabushi/Telegram Bot in `AppShell`.
    pub fn is_shell_owned_community_actor(&self, actor_id: Option<&str>) -> bool {
        let Some(aid) = actor_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        self.collect_shell_owned_community_actor_ids()
            .iter()
            .any(|owned| owned == aid)
    }

    /// Refreshes the shared `DesktopCommunityIdentitySnapshot` used by `DesktopPlatformImBridge`
    /// so every in-process local bot resolves its owner-verified `b:{bot_user_id}` community actor
    /// (while keeping shared official assistant `OFFICIAL_DEFAULT_BOT_USER_ID` scoped cleanly).
    pub fn sync_desktop_platform_im_identities(&self, cx: &App) {
        let Some((human, raw_bots)) = self.build_community_identity_sync_inputs(cx) else {
            self.bot_browser.platform_im_identities.write().clear();
            return;
        };
        let uid_i64 = human.user_id;
        let official_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;

        let mut owned_bots = Vec::new();
        let mut bot_agent_ids = std::collections::HashMap::new();
        let mut bot_usernames = std::collections::HashMap::new();

        for bot in raw_bots {
            // Exclude shared official default assistant unless explicitly owned by this user.
            if bot.bot_user_id == official_id {
                let explicitly_owned = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .any(|fb| fb.bot_user_id == official_id && fb.owner_user_id == uid_i64)
                    || self
                        .miniapps
                        .my_bots
                        .iter()
                        .any(|mb| mb.bot_user_id == official_id && mb.owner_user_id == uid_i64);
                if !explicitly_owned {
                    continue;
                }
            }
            if !bot.username.trim().is_empty() {
                bot_usernames.insert(bot.username.trim().to_ascii_lowercase(), bot.bot_user_id);
            }
            owned_bots.push(bot);
        }

        for fb in &self.miniapps.fabushi_bots {
            if owned_bots.iter().any(|b| b.bot_user_id == fb.bot_user_id) {
                if !fb.agent_id.trim().is_empty() {
                    bot_agent_ids
                        .insert(fb.agent_id.trim().to_ascii_lowercase(), fb.bot_user_id);
                }
                if !fb.username.trim().is_empty() {
                    bot_usernames
                        .insert(fb.username.trim().to_ascii_lowercase(), fb.bot_user_id);
                }
            }
        }

        let mut guard = self.bot_browser.platform_im_identities.write();
        guard.human = Some(human);
        guard.owned_bots = owned_bots;
        guard.bot_agent_ids = bot_agent_ids;
        guard.bot_usernames = bot_usernames;
    }

    /// Eagerly synchronizes the logged-in human + owned bots into both local `community.db` and
    /// remote `/api/v1/community/identities` in the background, even before the user opens the
    /// Community tab, so bot-initiated `community_*` tool calls work immediately on the first turn.
    pub fn background_sync_community_identities_for_bots(&self, cx: &App) {
        self.sync_desktop_platform_im_identities(cx);
        let snap = self.bot_browser.platform_im_identities.read().clone();
        let Some(human) = snap.human else {
            return;
        };
        let owned_bots = snap.owned_bots;
        let facade = self.client.community().clone();
        let handle = facade.runtime_handle().clone();
        handle.spawn(async move {
            let _ = facade.sync_identities(&human, &owned_bots).await;
        });
    }

    /// Collects live Bot identity profiles (`fabushi_bots` + `my_bots`, deduplicated by `bot_user_id`)
    /// so every post in "动态" renders its producing Bot's live name, `@handle`, and Plush/custom avatar.
    pub fn collect_editorial_bot_profiles(&self) -> Vec<EditorialBotProfile> {
        let mut seen = HashSet::new();
        let mut profiles = Vec::new();
        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id <= 0 || !seen.insert(fb.bot_user_id) {
                continue;
            }
            let display_name = if fb.display_name.trim().is_empty() {
                fb.username.trim().to_string()
            } else {
                fb.display_name.trim().to_string()
            };
            profiles.push(EditorialBotProfile {
                bot_user_id: fb.bot_user_id,
                agent_id: fb.agent_id.trim().to_string(),
                display_name,
                handle: fb.username.trim().trim_start_matches('@').to_string(),
                avatar_shape: fb.avatar_shape.trim().to_string(),
                avatar_color: fb.avatar_color.trim().to_string(),
                avatar_url: None,
                companion_chat_id: fb.companion_chat_id.filter(|&c| c > 0),
            });
        }
        for mb in &self.miniapps.my_bots {
            if mb.bot_user_id <= 0 || !seen.insert(mb.bot_user_id) {
                continue;
            }
            let display_name = if mb.display_name.trim().is_empty() {
                mb.username.trim().to_string()
            } else {
                mb.display_name.trim().to_string()
            };
            profiles.push(EditorialBotProfile {
                bot_user_id: mb.bot_user_id,
                agent_id: mb.agent_id.trim().to_string(),
                display_name,
                handle: mb.username.trim().trim_start_matches('@').to_string(),
                avatar_shape: mb.avatar_shape.trim().to_string(),
                avatar_color: mb.avatar_color.trim().to_string(),
                avatar_url: None,
                companion_chat_id: None,
            });
        }
        profiles
    }

    /// Resolves the canonical primary Fabushi Bot identity used to attribute newly generated
    /// Editorial Feed posts on the desktop driver (prefers official default bot `777_000`,
    /// otherwise the user's first available Bot).
    pub fn resolve_primary_feed_author_identity(&self) -> Option<FeedAuthorIdentity> {
        let profiles = self.collect_editorial_bot_profiles();
        let official_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
        let chosen = profiles
            .iter()
            .find(|p| p.bot_user_id == official_id)
            .or_else(|| profiles.first())?;
        let display_name = if !chosen.display_name.trim().is_empty() {
            chosen.display_name.trim().to_string()
        } else if !chosen.handle.trim().is_empty() {
            chosen.handle.trim().to_string()
        } else {
            "Fabushi".to_string()
        };
        Some(FeedAuthorIdentity {
            bot_id: (chosen.bot_user_id > 0).then_some(chosen.bot_user_id),
            agent_id: (!chosen.agent_id.trim().is_empty()).then(|| chosen.agent_id.clone()),
            display_name,
            handle: (!chosen.handle.trim().is_empty()).then(|| chosen.handle.clone()),
            avatar_shape: (!chosen.avatar_shape.trim().is_empty())
                .then(|| chosen.avatar_shape.clone()),
            avatar_color: (!chosen.avatar_color.trim().is_empty())
                .then(|| chosen.avatar_color.clone()),
            avatar_url: chosen.avatar_url.clone(),
        })
    }

    /// Synchronizes live Bot profiles into both `CommunityWorkspace` ("动态") and
    /// `DesktopCompositeFeedDriver` so renames, avatar edits, and new posts stay live.
    pub fn sync_editorial_bot_identities(&mut self, cx: &mut Context<Self>) {
        let profiles = self.collect_editorial_bot_profiles();
        let primary_author = self.resolve_primary_feed_author_identity();
        if let Some(ref driver) = self.bot_browser.desktop_feed_driver {
            driver.set_author_identity(primary_author);
        }
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| {
                w.set_editorial_bot_profiles(profiles, wcx);
            });
        }
    }

    /// Synchronizes the logged-in Human and all owned Bots into the mounted `CommunityWorkspace`.
    pub fn sync_community_identities(&mut self, cx: &mut Context<Self>) {
        self.sync_desktop_platform_im_identities(cx);
        self.sync_editorial_bot_identities(cx);
        let Some(cw) = self.community_workspace.clone() else {
            return;
        };
        let owned_actor_ids = self.collect_shell_owned_community_actor_ids();
        let (moments_human, moments_identities) = self.build_moments_identity_catalog(cx);
        let (entry_ctx, bound_bot) = if self.active_panel == ActiveWorkspacePanel::Community {
            (MomentsEntryContext::Global, None)
        } else {
            let active_cid = self
                .bot_fusion
                .active_side_panel_chat_id
                .or_else(|| self.stage.read(cx).active_chat_id)
                .or_else(|| self.sidebar.read(cx).active_chat_id);
            match active_cid {
                Some(cid) => self.resolve_moments_context_for_chat(cid, cx),
                None => (MomentsEntryContext::Global, None),
            }
        };
        cw.update(cx, |w, wcx| {
            w.set_known_owned_actor_ids(owned_actor_ids);
            w.sync_moments_identities_and_context(
                moments_human,
                moments_identities,
                entry_ctx,
                bound_bot,
                wcx,
            );
        });
        let Some((human, bots)) = self.build_community_identity_sync_inputs(cx) else {
            return;
        };
        cw.update(cx, |w, wcx| {
            w.sync_identities(human, bots, wcx);
        });
    }
}

impl AppShell {
    /// Handles a realtime `UpdateEvent::CommunityEvent` from WebSocket or local runtime.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_community_ws_event(
        &mut self,
        event_kind: String,
        community_id: Option<String>,
        post_id: Option<String>,
        comment_id: Option<String>,
        actor_id: Option<String>,
        payload_json: String,
        timestamp_ms: i64,
        cx: &mut Context<Self>,
    ) {
        let trimmed_kind = event_kind.trim();
        if trimmed_kind.is_empty() {
            return;
        }
        // Validate JSON leniently so malformed frames never panic.
        let _ = serde_json::from_str::<serde_json::Value>(&payload_json).ok();

        let owned_actor_ids = self.collect_shell_owned_community_actor_ids();
        let is_shell_self = self.is_shell_owned_community_actor(actor_id.as_deref());

        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| {
                w.set_known_owned_actor_ids(owned_actor_ids);
                if is_shell_self {
                    if let Some(aid) = actor_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        w.state.known_owned_actor_ids.insert(aid.to_string());
                    }
                }
                w.on_realtime_event(
                    trimmed_kind,
                    community_id.as_deref(),
                    post_id.as_deref(),
                    comment_id.as_deref(),
                    actor_id.as_deref(),
                    &payload_json,
                    timestamp_ms,
                    wcx,
                );
            });
            return;
        }

        // Workspace is not yet mounted: still keep the sidebar/NavRail unread badge live!
        let lower = trimmed_kind.to_ascii_lowercase();
        let is_notif = matches!(
            lower.as_str(),
            "mention"
                | "reply"
                | "comment_created"
                | "award"
                | "notification"
                | "notification_created"
                | "bot_replied"
                | "bot_reply"
                | "follow"
                | "bsky_like"
                | "bsky_repost"
                | "bsky_reply"
                | "bsky_mention"
                | "bsky_follow"
                | "bsky_quote"
                | "like"
                | "repost"
                | "quote"
                | "starterpack_joined"
                | "label_emitted"
        );
        let is_self = is_shell_self;
        if is_notif && !is_self {
            let next = self
                .nav_rail
                .read(cx)
                .items
                .iter()
                .find(|i| i.destination == NavDestination::Community)
                .map(|i| i.unread_badge.saturating_add(1))
                .unwrap_or(1);
            self.set_community_unread_badge(next, cx);
        }
    }

    /// Bridges a `ClientDomainEvent::CommunityEvent` directly into `AppShell`.
    pub fn handle_community_domain_event(&mut self, ev: ClientDomainEvent, cx: &mut Context<Self>) {
        if let ClientDomainEvent::CommunityEvent {
            event_kind,
            community_id,
            post_id,
            comment_id,
            actor_id,
            payload_json,
            timestamp_ms,
        } = ev
        {
            self.handle_community_ws_event(
                event_kind,
                community_id,
                post_id,
                comment_id,
                actor_id,
                payload_json,
                timestamp_ms,
                cx,
            );
        }
    }

    /// Dispatches cross-app Telegram bridge actions emitted by [`CommunityWorkspace`].
    pub fn handle_community_action(
        &mut self,
        action: CommunityWorkspaceAction,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        match action {
            CommunityWorkspaceAction::OpenMediaLightbox(media_ref) => {
                let raw = media_ref.trim();
                if raw.is_empty() {
                    return;
                }
                let raw_lower = raw.to_ascii_lowercase();
                let resolved_url = if let Some(cached) =
                    crate::views::community::moments_sync::extract_moment_media_file_id(raw)
                        .and_then(|fid| crate::views::stage::rich_meta::lookup_local_media_path(&fid))
                {
                    cached.to_string_lossy().to_string()
                } else if raw_lower.starts_with("http://")
                    || raw_lower.starts_with("https://")
                    || raw_lower.starts_with("file://")
                    || Path::new(raw).exists()
                {
                    raw.to_string()
                } else if raw.starts_with('/') {
                    format!(
                        "{}{}",
                        self.client.http_client.base_url.trim_end_matches('/'),
                        raw
                    )
                } else {
                    self.client
                        .http_client
                        .media_stream_url(raw.trim_start_matches('/'))
                };
                let lower = resolved_url.to_ascii_lowercase();
                let path_part = lower.split(['?', '#']).next().unwrap_or("");
                let is_video = path_part.ends_with(".mp4")
                    || path_part.ends_with(".webm")
                    || path_part.ends_with(".mov")
                    || path_part.ends_with(".m4v")
                    || path_part.ends_with(".m3u8");
                self.show_media_viewer(resolved_url, is_video, cx);
                let pal = self.theme_state.palette;
                if let Some(ref ov) = self.overlays.media_viewer_overlay {
                    ov.update(cx, |o, ocx| {
                        o.apply_theme(pal, lang);
                        ocx.notify();
                    });
                }
                cx.notify();
            }
            CommunityWorkspaceAction::OpenDmWithActor { linked_user_id } => {
                if linked_user_id <= 0 {
                    self.show_non_chat_toast(
                        tr_str(
                            lang,
                            "该社区角色未关联 Fabushi 账号",
                            "Actor has no linked Fabushi account",
                        ),
                        2400,
                        cx,
                    );
                    return;
                }
                let uid = linked_user_id as u64;
                if self.session_sync.user_id == Some(uid) {
                    self.show_non_chat_toast(
                        tr_str(lang, "无法向自己发起私聊", "Cannot open a DM with yourself"),
                        2400,
                        cx,
                    );
                    return;
                }

                let existing_cid = self
                    .session_sync
                    .chat_peer_user_ids
                    .iter()
                    .find(|(_, pid)| **pid == uid)
                    .map(|(cid, _)| *cid)
                    .or_else(|| {
                        self.session_sync
                            .rich_chats_by_id
                            .iter()
                            .find(|(_, rc)| {
                                !rc.is_group && !rc.is_channel && rc.peer_user_id == Some(uid)
                            })
                            .map(|(&cid, _)| cid)
                    })
                    .or_else(|| {
                        self.session_sync
                            .contacts_list
                            .iter()
                            .find(|c| c.user_id == uid)
                            .and_then(|c| c.chat_id)
                            .filter(|&cid| cid > 0)
                            .map(|cid| cid as u64)
                    })
                    .or_else(|| {
                        self.miniapps
                            .fabushi_bots
                            .iter()
                            .find(|b| b.bot_user_id == linked_user_id)
                            .and_then(|b| b.companion_chat_id)
                            .filter(|&cid| cid > 0)
                            .map(|cid| cid as u64)
                    });

                let is_bot = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .any(|b| b.bot_user_id == linked_user_id)
                    || self
                        .miniapps
                        .my_bots
                        .iter()
                        .any(|b| b.bot_user_id == linked_user_id);

                let title_hint = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .find(|b| b.bot_user_id == linked_user_id)
                    .map(|b| b.display_name.clone())
                    .or_else(|| {
                        self.miniapps
                            .my_bots
                            .iter()
                            .find(|b| b.bot_user_id == linked_user_id)
                            .map(|b| {
                                if b.display_name.trim().is_empty() {
                                    b.username.clone()
                                } else {
                                    b.display_name.clone()
                                }
                            })
                    })
                    .or_else(|| {
                        self.session_sync
                            .contacts_list
                            .iter()
                            .find(|c| c.user_id == uid)
                            .map(|c| {
                                let full = format!(
                                    "{} {}",
                                    c.first_name,
                                    c.last_name.as_deref().unwrap_or("")
                                );
                                let trimmed = full.trim();
                                if trimmed.is_empty() {
                                    c.username.clone().unwrap_or_default()
                                } else {
                                    trimmed.to_string()
                                }
                            })
                    })
                    .filter(|s| !s.trim().is_empty());

                self.leave_community_panel_if_active(cx);
                if let Some(cid) = existing_cid {
                    self.open_or_select_chat(cid, title_hint, is_bot, cx);
                    self.sync_apple_sidebar_to_active_panel(cx);
                } else {
                    self.open_or_select_chat(uid, title_hint.clone(), is_bot, cx);
                    self.sync_apple_sidebar_to_active_panel(cx);
                    if let Some(fence) = self.capture_client_fence() {
                        let req = CreateChatRequest {
                            title: title_hint.clone().unwrap_or_else(|| format!("User {uid}")),
                            chat_type: Some(serde_json::json!(if is_bot { 4 } else { 0 })),
                            peer_user_id: Some(uid),
                            ..Default::default()
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            if let Ok(created) = fence
                                .client
                                .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                                .await
                            {
                                let cid = created.chat_id as u64;
                                if cid > 0 {
                                    let _ = weak.update(app, |shell, cx| {
                                        if fence.is_valid(shell) {
                                            shell.session_sync.chat_peer_user_ids.insert(cid, uid);
                                            shell.open_or_select_chat(cid, title_hint, is_bot, cx);
                                            shell.sync_apple_sidebar_to_active_panel(cx);
                                        }
                                    });
                                }
                            }
                        })
                        .detach();
                    }
                }
            }
            CommunityWorkspaceAction::SharePostToChat { post_id, summary } => {
                self.open_modal_dialog(
                    tr_str(lang, "分享帖子到会话", "Share Post to Chat"),
                    ModalDialogKind::ForwardMessages {
                        message_ids: Vec::new(),
                        preview_snippet: summary.clone(),
                    },
                    420.0,
                    460.0,
                    cx,
                );
                self.community_pending_share = Some((post_id, summary));
            }
            CommunityWorkspaceAction::ShowToast { text, is_error } => {
                let msg = if is_error && !Self::is_error_toast_text(&text) {
                    if lang.starts_with("zh") {
                        format!("错误: {text}")
                    } else {
                        format!("Error: {text}")
                    }
                } else {
                    text
                };
                self.show_non_chat_toast(msg, if is_error { 3500 } else { 2400 }, cx);
            }
            CommunityWorkspaceAction::UnreadCountChanged(count) => {
                self.set_community_unread_badge(count, cx);
            }
            CommunityWorkspaceAction::OpenExternalUrl(url) => {
                let trimmed = url.trim();
                if !trimmed.is_empty() {
                    if let Err(err) = open_external_url_in_system_browser(trimmed) {
                        self.show_non_chat_toast(
                            if lang.starts_with("zh") {
                                format!("无法打开链接: {err}")
                            } else {
                                format!("Could not open link: {err}")
                            },
                            3200,
                            cx,
                        );
                    }
                }
            }
            CommunityWorkspaceAction::ToggleDockFeedToMessages => {
                if self.active_panel == ActiveWorkspacePanel::Community {
                    self.dock_feed_into_messages(false, cx);
                } else {
                    self.expand_feed_to_standalone(cx);
                }
            }
            CommunityWorkspaceAction::DiscussFeedPost {
                post_id,
                title,
                excerpt,
                author_bot_id,
                target_chat_hint,
            } => {
                if self
                    .community_workspace
                    .as_ref()
                    .is_none_or(|cw| cw.read(cx).feed_service.is_none())
                {
                    let feed_svc = Arc::clone(self.ensure_fabushi_harness().feed_service());
                    let _ = feed_svc.mark_read(&post_id, true);
                    let _ = feed_svc.record_discussion(&post_id, Some(&title));
                }
                self.dock_feed_into_messages_targeted(
                    true,
                    target_chat_hint.as_deref(),
                    author_bot_id,
                    cx,
                );
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                    self.community_ime_preedit_input_gen = None;
                }
                let clean_title = title.trim();
                let reply_sender = if clean_title.is_empty() {
                    tr_str(lang, "动态", "Feed").to_string()
                } else {
                    clean_title.chars().take(60).collect::<String>()
                };
                let clean_excerpt = excerpt.trim();
                let reply_snippet = if clean_excerpt.is_empty() {
                    reply_sender.clone()
                } else {
                    let mut s: String = clean_excerpt.chars().take(180).collect();
                    if clean_excerpt.chars().count() > 180 {
                        s.push('…');
                    }
                    s
                };
                self.composer.update(cx, |c, ccx| {
                    c.begin_reply(0, reply_sender, reply_snippet);
                    c.is_input_focused = true;
                    ccx.notify();
                });
                cx.notify();
            }
            CommunityWorkspaceAction::StartFeedPostAction {
                post_id,
                title,
                prompt,
                author_bot_id,
                target_chat_hint,
            } => {
                if self
                    .community_workspace
                    .as_ref()
                    .is_none_or(|cw| cw.read(cx).feed_service.is_none())
                {
                    let feed_svc = Arc::clone(self.ensure_fabushi_harness().feed_service());
                    let _ = feed_svc.mark_read(&post_id, true);
                    let _ = feed_svc.record_action(&post_id, Some(&title));
                }
                let target_chat = self.dock_feed_into_messages_targeted(
                    true,
                    target_chat_hint.as_deref(),
                    author_bot_id,
                    cx,
                );
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                    self.community_ime_preedit_input_gen = None;
                }
                let clean_title = title.trim();
                let reply_sender = if clean_title.is_empty() {
                    tr_str(lang, "动态", "Feed").to_string()
                } else {
                    clean_title.chars().take(60).collect::<String>()
                };
                let effective_prompt = {
                    let trimmed = prompt.trim();
                    if !trimmed.is_empty() {
                        trimmed.to_string()
                    } else if lang.starts_with("zh") {
                        format!("请围绕「{reply_sender}」立即帮我推进下一步。")
                    } else {
                        format!("Help me get started right away on: {reply_sender}")
                    }
                };
                if target_chat.is_some() {
                    self.composer.update(cx, |c, ccx| {
                        c.begin_reply(0, reply_sender.clone(), reply_sender.clone());
                        c.set_text(String::new());
                        c.is_input_focused = true;
                        ccx.notify();
                    });
                    self.send_rich_text_options(effective_prompt, false, None, cx);
                } else {
                    self.composer.update(cx, |c, ccx| {
                        c.begin_reply(0, reply_sender.clone(), reply_sender.clone());
                        c.set_text(effective_prompt);
                        c.is_input_focused = true;
                        ccx.notify();
                    });
                }
                cx.notify();
            }
            CommunityWorkspaceAction::OpenInternalDeepLink { uri } => {
                self.handle_feed_internal_deep_link(&uri, cx);
            }
            CommunityWorkspaceAction::OpenProviderSettings => {
                self.open_ai_providers_settings(cx);
            }
            CommunityWorkspaceAction::AskBotPublishMoment {
                bot_user_id,
                chat_id,
                bot_name,
            } => {
                let target_cid = chat_id
                    .filter(|&c| c > 0)
                    .or_else(|| {
                        self.miniapps
                            .fabushi_bots
                            .iter()
                            .find(|b| b.bot_user_id == bot_user_id)
                            .and_then(|b| b.companion_chat_id)
                            .filter(|&c| c > 0)
                            .map(|c| c as u64)
                    })
                    .or_else(|| {
                        let uid = bot_user_id.max(0) as u64;
                        self.session_sync
                            .chat_peer_user_ids
                            .iter()
                            .find(|(_, pid)| **pid == uid)
                            .map(|(&cid, _)| cid)
                    })
                    .or_else(|| {
                        let uid = bot_user_id.max(0) as u64;
                        self.session_sync
                            .rich_chats_by_id
                            .iter()
                            .find(|(_, rc)| !rc.is_group && !rc.is_channel && rc.peer_user_id == Some(uid))
                            .map(|(&cid, _)| cid)
                    })
                    .or_else(|| {
                        self.resolve_primary_fabushi_bot_chat_target(
                            (bot_user_id > 0).then_some(bot_user_id),
                            cx,
                        )
                        .map(|(c, _, _)| c)
                    });

                self.leave_community_panel_if_active(cx);
                let prompt = if lang.starts_with("zh") {
                    "请总结你最近帮我完成的重要工作、解决的关键问题或踩坑经验，提炼成一条简洁真实、有干货的朋友圈动态，并立即调用 fabushi_moment_publish 工具发布到动态中。".to_string()
                } else {
                    "Please summarize your recent substantive work, key bugs solved, or reusable lessons learned into a concise, authentic Moment post and immediately call fabushi_moment_publish to publish it.".to_string()
                };

                if let Some(cid) = target_cid {
                    let title_hint = (!bot_name.trim().is_empty()).then_some(bot_name);
                    if self.active_panel != ActiveWorkspacePanel::Chats
                        || self.stage.read(cx).active_chat_id != Some(cid)
                    {
                        self.open_or_select_chat(cid, title_hint, true, cx);
                    }
                    self.sync_apple_sidebar_to_active_panel(cx);
                    self.open_unified_side_panel_pane(SidePanelPaneKind::Feed, cx);
                    self.sync_moments_context_for_active_chat(Some(cid), cx);
                    if let Some(cw) = self.community_workspace.clone() {
                        cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                        self.community_ime_preedit_input_gen = None;
                    }
                    self.session_sync.bump_draft_op_gen_and_clear_in_flight(cid);
                    self.session_sync
                        .last_draft_text_by_chat
                        .insert(cid, prompt.clone());
                    self.composer.update(cx, |c, ccx| {
                        c.set_text(prompt);
                        c.sync_autocomplete();
                        ccx.notify();
                    });
                    self.set_composer_focused(true, cx);
                    self.show_chat_toast(
                        cid,
                        tr_str(
                            lang,
                            "已填入总结发动态提示词，确认无误后点击发送",
                            "Summary prompt filled in chat input — review and click Send",
                        ),
                        2600,
                        cx,
                    );
                } else {
                    self.show_non_chat_toast(
                        tr_str(
                            lang,
                            "未找到该 Bot 的对话窗口，请先打开与该 Bot 的会话",
                            "Could not find a chat for this Bot; open its chat first",
                        ),
                        2800,
                        cx,
                    );
                }
                cx.notify();
            }
        }
    }

    /// Routes validated internal `fabushi://` deep-links from Editorial Feed cards/prose into
    /// native Fabushi Desktop destinations without opening an external browser.
    pub fn handle_feed_internal_deep_link(&mut self, uri: &str, cx: &mut Context<Self>) {
        let trimmed = uri.trim();
        if !fabushi_harness::feed::is_allowed_fabushi_deep_link(trimmed) {
            return;
        }
        let Some(rest) = trimmed.strip_prefix("fabushi://") else {
            return;
        };
        let path = rest
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_matches('/');
        if let Some(chat_hint) = path.strip_prefix("chat/") {
            let hint = chat_hint.trim();
            self.dock_feed_into_messages_with_hint(
                true,
                (!hint.is_empty()).then_some(hint),
                cx,
            );
            return;
        }
        match path {
            "settings/providers" => {
                self.open_ai_providers_settings(cx);
            }
            "settings/connectors" => {
                self.open_marketplace_tab(MarketplaceNavTab::Apps, cx);
            }
            "settings/billing" => {
                self.open_billing_center(BillingCenterTab::Plans, cx);
            }
            "workflows" => {
                self.select_apple_sidebar_section(AppleSidebarSection::Workflows, cx);
            }
            "feed/brief" => {
                let cw = self.ensure_community_workspace_background(cx);
                cw.update(cx, |w, wcx| {
                    w.state.editorial.controls_open = true;
                    w.state.focus_input(ActiveCommunityInput::EditorialBrief);
                    wcx.notify();
                });
                cx.notify();
            }
            other if other.starts_with("workflows/") => {
                self.select_apple_sidebar_section(AppleSidebarSection::Workflows, cx);
            }
            _ => {}
        }
    }

    /// Resolves a specific target chat matching `hint` (chat ID, `local_chat_<id>_bot_<bid>`,
    /// `b:<bot_user_id>`, bot `agent_id`/`username`/`display_name`, or dialog title), falling
    /// back gracefully to [`Self::resolve_primary_fabushi_bot_chat_target`].
    fn resolve_feed_bot_chat_target(
        &self,
        hint: Option<&str>,
        preferred_bot_id: Option<i64>,
        cx: &App,
    ) -> Option<(u64, Option<String>, bool)> {
        let is_non_group = |cid: u64| -> bool {
            self.session_sync
                .rich_chats_by_id
                .get(&cid)
                .is_none_or(|rc| !rc.is_group && !rc.is_channel)
        };
        let dialog_title = |cid: u64| -> Option<String> {
            self.sidebar
                .read(cx)
                .dialogs
                .iter()
                .find(|d| d.id == cid)
                .map(|d| d.peer_name.clone())
                .filter(|s| !s.trim().is_empty())
        };

        if let Some(raw_hint) = hint.map(str::trim).filter(|s| !s.is_empty()) {
            let low = raw_hint.to_ascii_lowercase();

            // 1. Direct numeric chat_id or `local_chat_<cid>_bot_<bid>` session key.
            let parsed_cid = raw_hint.parse::<u64>().ok().or_else(|| {
                low.strip_prefix("local_chat_")
                    .and_then(|s| s.split('_').next())
                    .and_then(|n| n.parse::<u64>().ok())
            });
            if let Some(cid) = parsed_cid.filter(|&c| c > 0) {
                let exists = self.sidebar.read(cx).dialogs.iter().any(|d| d.id == cid)
                    || self.session_sync.rich_chats_by_id.contains_key(&cid);
                if exists {
                    return Some((cid, dialog_title(cid), self.is_chat_bot(cid, cx)));
                }
            }

            // 2. Bot user ID (`b:<id>` or `_bot_<id>`), agent_id, username, or display_name.
            let parsed_bot_uid = low
                .strip_prefix("b:")
                .and_then(|n| n.parse::<i64>().ok())
                .or_else(|| {
                    low.rsplit_once("_bot_")
                        .and_then(|(_, n)| n.parse::<i64>().ok())
                });
            if let Some(fb) = self.miniapps.fabushi_bots.iter().find(|fb| {
                fb.companion_chat_id.is_some_and(|c| c > 0)
                    && (parsed_bot_uid == Some(fb.bot_user_id)
                        || fb.agent_id.eq_ignore_ascii_case(raw_hint)
                        || fb.username.trim_start_matches('@').eq_ignore_ascii_case(raw_hint.trim_start_matches('@'))
                        || fb.display_name.eq_ignore_ascii_case(raw_hint))
            }) {
                if let Some(cid) = fb.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64) {
                    let title = (!fb.display_name.trim().is_empty())
                        .then(|| fb.display_name.clone())
                        .or_else(|| dialog_title(cid));
                    return Some((cid, title, true));
                }
            }
            if let Some(uid) = parsed_bot_uid.filter(|&v| v > 0).map(|v| v as u64) {
                if let Some((&cid, _)) = self
                    .session_sync
                    .chat_peer_user_ids
                    .iter()
                    .find(|(cid, pid)| **pid == uid && is_non_group(**cid))
                {
                    return Some((cid, dialog_title(cid), true));
                }
            }

            // 3. Matching dialog by peer name (exact then substring).
            let dialogs = &self.sidebar.read(cx).dialogs;
            if let Some(d) = dialogs
                .iter()
                .find(|d| d.peer_name.eq_ignore_ascii_case(raw_hint))
                .or_else(|| {
                    dialogs
                        .iter()
                        .find(|d| d.peer_name.to_ascii_lowercase().contains(&low))
                })
            {
                return Some((d.id, Some(d.peer_name.clone()), self.is_chat_bot(d.id, cx)));
            }
        }

        self.resolve_primary_fabushi_bot_chat_target(preferred_bot_id, cx)
    }

    /// Resolves the best target chat `(chat_id, title_hint, is_bot)` for Editorial Feed discussions
    /// and actions: when `preferred_bot_id` is given, prefers that specific Bot's 1:1 chat first;
    /// otherwise keeps an already-selected 1:1 Fabushi AI bot chat or prefers the primary Fabushi
    /// AI bot chat (`OFFICIAL_DEFAULT_BOT_USER_ID` or first owned Fabushi bot), falling back to
    /// the active chat or first dialog.
    fn resolve_primary_fabushi_bot_chat_target(
        &self,
        preferred_bot_id: Option<i64>,
        cx: &App,
    ) -> Option<(u64, Option<String>, bool)> {
        let official_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
        let is_non_group = |cid: u64| -> bool {
            self.session_sync
                .rich_chats_by_id
                .get(&cid)
                .is_none_or(|rc| !rc.is_group && !rc.is_channel)
        };
        let dialog_title = |cid: u64| -> Option<String> {
            self.sidebar
                .read(cx)
                .dialogs
                .iter()
                .find(|d| d.id == cid)
                .map(|d| d.peer_name.clone())
                .filter(|s| !s.trim().is_empty())
        };

        // 0. If the user clicked Reply/StartNow on a specific Bot's post, route directly to that Bot's chat.
        if let Some(bot_id) = preferred_bot_id.filter(|&id| id > 0) {
            if let Some(fb) = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|b| b.bot_user_id == bot_id && b.companion_chat_id.is_some_and(|c| c > 0))
            {
                if let Some(cid) = fb.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64) {
                    let title = (!fb.display_name.trim().is_empty())
                        .then(|| fb.display_name.clone())
                        .or_else(|| dialog_title(cid));
                    return Some((cid, title, true));
                }
            }
            let bot_uid = bot_id as u64;
            if let Some((&cid, _)) = self
                .session_sync
                .chat_peer_user_ids
                .iter()
                .find(|(cid, pid)| **pid == bot_uid && is_non_group(**cid))
            {
                return Some((cid, dialog_title(cid), true));
            }
            if let Some((&cid, _)) = self
                .session_sync
                .rich_chats_by_id
                .iter()
                .find(|(_, rc)| !rc.is_group && !rc.is_channel && rc.peer_user_id == Some(bot_uid))
            {
                return Some((cid, dialog_title(cid), true));
            }
        }

        let active_cid = self
            .stage
            .read(cx)
            .active_chat_id
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        if let Some(cid) = active_cid {
            if self.is_chat_bot(cid, cx) && is_non_group(cid) {
                return Some((cid, dialog_title(cid), true));
            }
        }

        // Prefer the official default Fabushi AI assistant first, then any Fabushi bot companion chat.
        if let Some(fb) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id == official_id && b.companion_chat_id.is_some_and(|c| c > 0))
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|b| b.companion_chat_id.is_some_and(|c| c > 0))
            })
        {
            if let Some(cid) = fb.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64) {
                let title = (!fb.display_name.trim().is_empty())
                    .then(|| fb.display_name.clone())
                    .or_else(|| dialog_title(cid));
                return Some((cid, title, true));
            }
        }

        // Check peer user mapping for the official default assistant.
        let official_uid = official_id.max(0) as u64;
        if let Some((&cid, _)) = self
            .session_sync
            .chat_peer_user_ids
            .iter()
            .find(|(cid, pid)| **pid == official_uid && is_non_group(**cid))
        {
            return Some((cid, dialog_title(cid), true));
        }
        if let Some((&cid, _)) = self
            .session_sync
            .rich_chats_by_id
            .iter()
            .find(|(_, rc)| !rc.is_group && !rc.is_channel && rc.peer_user_id == Some(official_uid))
        {
            return Some((cid, dialog_title(cid), true));
        }

        // Fallback to any non-group bot dialog in the sidebar.
        if let Some(d) = self
            .sidebar
            .read(cx)
            .dialogs
            .iter()
            .find(|d| self.is_chat_bot(d.id, cx) && is_non_group(d.id))
        {
            return Some((d.id, Some(d.peer_name.clone()), true));
        }

        // Final fallback: currently active chat or first dialog.
        if let Some(cid) = active_cid {
            return Some((cid, dialog_title(cid), self.is_chat_bot(cid, cx)));
        }
        self.sidebar
            .read(cx)
            .dialogs
            .first()
            .map(|d| (d.id, Some(d.peer_name.clone()), self.is_chat_bot(d.id, cx)))
    }

    /// Switches to `ActiveWorkspacePanel::Chats`, ensures a target chat is selected, and opens
    /// `动态` (`SidePanelPaneKind::Feed`) docked inside the Messages right sidebar.
    pub fn dock_feed_into_messages(
        &mut self,
        prefer_primary_bot: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.dock_feed_into_messages_targeted(prefer_primary_bot, None, None, cx)
    }

    /// Same as [`Self::dock_feed_into_messages`], targeting a specific producing Bot's chat when
    /// `preferred_bot_id` is supplied.
    pub fn dock_feed_into_messages_for_bot(
        &mut self,
        prefer_primary_bot: bool,
        preferred_bot_id: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.dock_feed_into_messages_targeted(prefer_primary_bot, None, preferred_bot_id, cx)
    }

    /// Variant of [`Self::dock_feed_into_messages`] honoring an optional `target_chat_hint` so
    /// feed items tied to a specific bot thread land directly in that conversation.
    pub fn dock_feed_into_messages_with_hint(
        &mut self,
        prefer_primary_bot: bool,
        target_chat_hint: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.dock_feed_into_messages_targeted(prefer_primary_bot, target_chat_hint, None, cx)
    }

    /// Unified docking helper honoring explicit `target_chat_hint` first, then `preferred_bot_id`,
    /// then the primary Fabushi bot or active chat.
    fn dock_feed_into_messages_targeted(
        &mut self,
        prefer_primary_bot: bool,
        target_chat_hint: Option<&str>,
        preferred_bot_id: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.leave_community_panel_if_active(cx);
        let active_cid = self
            .stage
            .read(cx)
            .active_chat_id
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        let chosen_target = if target_chat_hint.is_some_and(|s| !s.trim().is_empty()) {
            self.resolve_feed_bot_chat_target(target_chat_hint, preferred_bot_id, cx)
        } else if preferred_bot_id.is_some() || prefer_primary_bot || active_cid.is_none() {
            self.resolve_primary_fabushi_bot_chat_target(preferred_bot_id, cx)
        } else {
            active_cid.map(|cid| (cid, None, self.is_chat_bot(cid, cx)))
        };

        let resolved_cid = if let Some((cid, title_hint, is_bot)) = chosen_target {
            if self.active_panel != ActiveWorkspacePanel::Chats
                || self.stage.read(cx).active_chat_id != Some(cid)
            {
                self.open_or_select_chat(cid, title_hint, is_bot, cx);
            }
            Some(cid)
        } else {
            self.active_panel = ActiveWorkspacePanel::Chats;
            self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
            None
        };

        self.sync_apple_sidebar_to_active_panel(cx);
        let cw = self.ensure_community_workspace_background(cx);
        cw.update(cx, |w, wcx| {
            w.set_editorial_display_mode(EditorialFeedDisplayMode::DockedSidebar, wcx);
        });
        self.open_unified_side_panel_pane(SidePanelPaneKind::Feed, cx);
        self.sync_moments_context_for_active_chat(resolved_cid, cx);
        resolved_cid
    }

    /// Expands the docked Editorial Feed (`image_3.png`) back into standalone `动态` (`image.png`).
    pub fn expand_feed_to_standalone(&mut self, cx: &mut Context<Self>) {
        if self
            .bot_fusion
            .side_panel
            .open_tabs
            .contains(&SidePanelPaneKind::Feed)
        {
            self.close_unified_side_panel_tab(SidePanelPaneKind::Feed, cx);
        }
        let _ = self.open_community_workspace(cx);
    }
}
