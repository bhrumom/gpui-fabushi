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
use gpui_telegram_media::media::audio::MusicPlaybackState;
use gpui_telegram_proto::contracts::CreateChatRequest;
use gpui_telegram_proto::creations::{
    BookChapter, BookPage, BookPayload, BookRichBlock, BookUserState, ChordEvent, CoverArtwork,
    CreateCreationRequest, CreationKind, CreationPayload, CreationReviewStatus, CreationVisibility,
    InstrumentSpec, MusicPayload, MusicTrack, MusicUserState, NoteEvent, SyncedLyricLine,
    SynthWaveform, UserCreationDto,
};
use gpui_telegram_proto::fabushi_scenes_contracts::{CodeSceneDto, CodeSceneFeedTab};
use gpui_telegram_proto::fabushi_shop_contracts::{
    CreateShopGoodsRequest, DEFAULT_SHOP_CURRENCY, DEFAULT_SHOP_GOODS_CATEGORY,
    DEFAULT_SHOP_SELLER_KIND, FabushiShopGoodsDto, FabushiShopGoodsStatus, ShopGoodsListQuery,
    UpdateShopGoodsRequest,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, is_game_miniapp_category, normalize_miniapp_category,
};

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::app_shell::shell_floating_dock::catalog_item_to_temp_creation;
use crate::views::app_shell::shell_state::{
    FloatingGameTarget, GlobalFloatingDockMode, GlobalFloatingMediaKind,
};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::community::{
    ActiveCommunityInput, CommunityRoute, CommunityWorkspace, CommunityWorkspaceAction,
    EditorialBotProfile, EditorialFeedDisplayMode, MomentsBookItem, MomentsEntryContext,
    MomentsFeedTab, MomentsGameItem, MomentsGameSource, MomentsIdentityOption,
    MomentsMusicAlbumItem, MomentsMusicTrackItem, MomentsProfileTab, MomentsSubView,
    clean_moment_handle, effective_post_author_id,
};
use crate::views::content_hub::apple_primitives::parse_hex_color;
use crate::views::content_hub::{ContentHubInputTarget, ContentHubSection, MarketplaceNavTab};
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::side_panel::SidePanelPaneKind;
use crate::views::scenes::{
    ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload,
};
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
        let proactive_service = Arc::clone(harness.proactive_service());

        let is_auth = self.is_authenticated;
        let cw = if let Some(existing) = self.community_workspace.clone() {
            let needs_attach = existing
                .read(cx)
                .feed_service
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &feed_service));
            let needs_proactive_attach = existing
                .read(cx)
                .proactive_service
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &proactive_service));
            existing.update(cx, |w, wcx| {
                w.set_host_authenticated(is_auth);
                w.set_host_sidebar_width(sidebar_w);
                w.set_known_owned_actor_ids(owned_actor_ids);
                w.set_editorial_bot_profiles(editorial_bots, wcx);
                if needs_attach {
                    w.attach_feed_service(Arc::clone(&feed_service), wcx);
                }
                if needs_proactive_attach {
                    w.attach_proactive_service(Arc::clone(&proactive_service), wcx);
                }
            });
            existing
        } else {
            let client = Arc::clone(&self.client);
            let feed_for_init = Arc::clone(&feed_service);
            let proactive_for_init = Arc::clone(&proactive_service);
            let created = cx.new(|wcx| {
                let mut w = CommunityWorkspace::new(client, pal, lang, wcx);
                w.set_host_authenticated(is_auth);
                w.set_host_sidebar_width(sidebar_w);
                w.set_known_owned_actor_ids(owned_actor_ids);
                w.set_editorial_bot_profiles(editorial_bots, wcx);
                w.attach_feed_service(feed_for_init, wcx);
                w.attach_proactive_service(proactive_for_init, wcx);
                w
            });
            let mut last_input_gen = created.read(cx).active_input_generation();
            let mut last_moments_nav = {
                let m = &created.read(cx).state.moments;
                (
                    m.sub_view.clone(),
                    m.feed_tab,
                    m.profile_tab,
                    m.music_filter,
                    m.books_filter,
                    m.games_filter,
                    m.shop_filter,
                )
            };
            cx.observe(&created, move |shell, cw, cx| {
                let (cur_input, cur_gen, cur_moments_nav) = {
                    let r = cw.read(cx);
                    let m = &r.state.moments;
                    (
                        r.state.active_input,
                        r.active_input_generation(),
                        (
                            m.sub_view.clone(),
                            m.feed_tab,
                            m.profile_tab,
                            m.music_filter,
                            m.books_filter,
                            m.games_filter,
                            m.shop_filter,
                        ),
                    )
                };
                if cur_moments_nav != last_moments_nav {
                    last_moments_nav = cur_moments_nav;
                    shell.persist_workspace_tab_session_now(cx);
                }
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
            self.sync_moments_vertical_snapshots(cx);
            created
        };

        self.ensure_feed_event_listener(cx);
        self.ensure_proactive_event_listener(cx);
        cw
    }

    /// Runs an immediate living-Moments organize pass (due proactive commitments + sleep-time
    /// dreaming consolidation + real multi-bot feed generation + server sync) without leaving
    /// the Moments surface. When `target_bot` is `Some((bot_user_id, bot_name))`, focuses the
    /// reflection directly on that specific Bot and publishes under its identity.
    pub(crate) fn run_living_moments_organize_pass(
        &mut self,
        target_bot: Option<(i64, String)>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let harness = self.ensure_fabushi_harness();
        let feed_service = Arc::clone(harness.feed_service());
        let proactive_service = Arc::clone(harness.proactive_service());
        let driver_opt = self.bot_browser.desktop_feed_driver.clone();
        if let Some(ref drv) = driver_opt {
            harness.bind_desktop_feed_driver(drv);
        }

        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| {
                w.state.moments.butler_status.is_organizing = true;
                w.state.editorial.provider_unavailable_reason = None;
                wcx.notify();
            });
        }

        let loading_toast = match &target_bot {
            Some((_, name)) if !name.trim().is_empty() => {
                if is_zh {
                    format!("正在让「{}」整理近期进展并发布动态…", name.trim())
                } else {
                    format!("Asking {} to reflect and publish a Moment…", name.trim())
                }
            }
            _ => tr_str(
                &lang,
                "正在检查跟进计划并整理最新动态…",
                "Checking active watches and organizing Living Moments…",
            )
            .to_string(),
        };
        self.show_non_chat_toast(loading_toast, 2400, cx);

        let target_bot_identity = target_bot.as_ref().and_then(|(bid, bname)| {
            (*bid > 0).then(|| {
                let matched = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .find(|b| b.bot_user_id == *bid);
                let display_name = if !bname.trim().is_empty() {
                    bname.trim().to_string()
                } else {
                    matched
                        .map(|b| b.display_name.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Fabushi".to_string())
                };
                FeedAuthorIdentity {
                    bot_id: Some(*bid),
                    agent_id: matched.map(|b| b.agent_id.clone()),
                    display_name,
                    handle: matched.and_then(|b| {
                        let u = b.username.trim();
                        (!u.is_empty()).then(|| u.to_string())
                    }),
                    avatar_shape: matched.and_then(|b| {
                        let s = b.avatar_shape.trim();
                        (!s.is_empty()).then(|| s.to_string())
                    }),
                    avatar_color: matched.and_then(|b| {
                        let c = b.avatar_color.trim();
                        (!c.is_empty()).then(|| c.to_string())
                    }),
                    avatar_url: None,
                }
            })
        });

        let bot_key_opt = target_bot
            .as_ref()
            .and_then(|(bid, _)| (*bid > 0).then(|| bid.to_string()));
        let target_bot_name = target_bot.as_ref().map(|(_, n)| n.clone());
        let topic_prompt = target_bot.as_ref().map(|_| {
            if is_zh {
                "请基于该助手最近与用户的真实协作进展、攻克的问题、沉淀的经验或待跟进事项，整理发布一条简洁高价值的管家动态（不编造事实、不输出调试日志）。".to_string()
            } else {
                "Summarize a genuinely useful recent milestone, solved problem, or actionable observation from this assistant's real collaboration history into a concise butler Moment (no fabricated facts or raw logs).".to_string()
            }
        });
        let trigger = if target_bot.is_some() {
            fabushi_harness::feed::FeedTriggerKind::UserCreated
        } else {
            fabushi_harness::feed::FeedTriggerKind::OnDemand
        };

        let moment_sync_cb = self.build_bot_moment_published_callback(Arc::clone(&feed_service));
        let rt_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            struct AuthorIdentityRestoreGuard {
                driver: Option<Arc<super::desktop_feed_driver::DesktopCompositeFeedDriver>>,
                previous: Option<FeedAuthorIdentity>,
            }
            impl Drop for AuthorIdentityRestoreGuard {
                fn drop(&mut self) {
                    if let Some(ref drv) = self.driver {
                        drv.set_author_identity(self.previous.clone());
                    }
                }
            }

            let (tx, rx) = futures::channel::oneshot::channel();
            let feed_service_bg = Arc::clone(&feed_service);
            rt_handle.spawn(async move {
                let _restore_guard = if let (Some(drv), Some(override_id)) =
                    (driver_opt.clone(), target_bot_identity)
                {
                    let prev = drv.get_author_identity();
                    drv.set_author_identity(Some(override_id));
                    Some(AuthorIdentityRestoreGuard {
                        driver: Some(drv),
                        previous: prev,
                    })
                } else {
                    None
                };

                let due_reports = proactive_service.run_due_commitments().await.unwrap_or_default();
                let dreaming_report = proactive_service
                    .run_dreaming_now(bot_key_opt.as_deref())
                    .await
                    .ok();
                if let Some(ref dr) = dreaming_report {
                    if let Some(ref post_id) = dr.published_moment_id {
                        if let Ok(Some(post)) = feed_service_bg.get_post(post_id) {
                            (moment_sync_cb)(post);
                        }
                    }
                }

                let gen_res = feed_service_bg.generate_now(topic_prompt, trigger).await;
                let created_post = match &gen_res {
                    Ok(fabushi_harness::feed::FeedGenerationOutcome::Created { post }) => {
                        (moment_sync_cb)(post.clone());
                        Some(post.title.clone())
                    }
                    _ => None,
                };
                let _ = tx.send((due_reports.len(), dreaming_report, gen_res, created_post));
            });

            let Ok((checked_count, dreaming_opt, gen_res, created_title)) = rx.await else {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(cw) = shell.community_workspace.clone() {
                        cw.update(cx, |w, wcx| {
                            w.state.moments.butler_status.is_organizing = false;
                            wcx.notify();
                        });
                    }
                });
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                let unread_opt = feed_service
                    .snapshot(1)
                    .ok()
                    .map(|s| s.unread_count.min(u32::MAX as usize) as u32);
                if let Some(cw) = shell.community_workspace.clone() {
                    cw.update(cx, |w, wcx| {
                        w.state.moments.butler_status.is_organizing = false;
                        if let Err(fabushi_harness::feed::FeedDriverError::Unavailable(ref msg)) =
                            gen_res
                        {
                            w.state.editorial.provider_unavailable_reason = Some(msg.clone());
                        }
                        w.refresh_editorial_feed(wcx);
                        w.refresh_butler_status(wcx);
                        w.sync_moments_from_server(wcx);
                    });
                }
                if let Some(unread) = unread_opt {
                    shell.set_community_unread_badge(unread, cx);
                }
                shell.sync_local_workflows_to_tasks_workspace(cx);

                let dreaming_published = dreaming_opt
                    .as_ref()
                    .and_then(|d| d.published_moment_id.as_ref())
                    .is_some();
                let toast = if let Some(title) = created_title {
                    let bot_prefix = target_bot_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match (is_zh, bot_prefix) {
                        (true, Some(name)) => format!("「{name}」已发布新动态：{title}"),
                        (true, None) => format!("已整理并发布新动态：{title}"),
                        (false, Some(name)) => format!("{name} published a Moment: {title}"),
                        (false, None) => format!("Published a fresh Moment: {title}"),
                    }
                } else if dreaming_published {
                    if is_zh {
                        "已完成复盘整理，并在动态中发布了离线笔记".to_string()
                    } else {
                        "Consolidated recent progress into a new Reflection Moment".to_string()
                    }
                } else {
                    match gen_res {
                        Err(fabushi_harness::feed::FeedDriverError::Unavailable(msg)) => msg,
                        Err(fabushi_harness::feed::FeedDriverError::Failed(msg)) => msg,
                        Ok(fabushi_harness::feed::FeedGenerationOutcome::SkippedDuplicate {
                            reason,
                        }) => {
                            let clean = reason.trim();
                            if is_zh {
                                if checked_count > 0 {
                                    format!("已检查 {checked_count} 项跟进计划，暂无需新增重复动态")
                                } else if !clean.is_empty() {
                                    format!("暂未发现需要新增的新动态：{clean}")
                                } else {
                                    "当前一切平稳，暂无需要新增的动态".to_string()
                                }
                            } else if checked_count > 0 {
                                format!("Checked {checked_count} active watches; no new Moment needed")
                            } else if !clean.is_empty() {
                                format!("No fresh Moment added: {clean}")
                            } else {
                                "All quiet — no new Moment needed right now".to_string()
                            }
                        }
                        Ok(fabushi_harness::feed::FeedGenerationOutcome::Created { .. }) => {
                            tr_str(&lang, "已发布一条新动态", "Published a new Moment").to_string()
                        }
                    }
                };
                shell.show_non_chat_toast(toast, 3000, cx);
                cx.notify();
            });
        })
        .detach();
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
            let _ = driver.sync_multi_bot_and_memory_profile_signals();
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
            self.hydrate_moments_verticals_if_needed(cx);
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
        let wants_guest_login = open_composer && !self.is_authenticated;
        let effective_open_composer = open_composer && self.is_authenticated;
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
            w.open_global_moments_view(effective_open_composer, wcx);
        });
        if wants_guest_login {
            let _ = self.require_auth_or_prompt_login(
                "登录后即可发布动态",
                "Sign in to publish a Moment",
                cx,
            );
        }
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
        let canonical_human_seed = crate::components::avatar::canonical_user_avatar_seed(
            uid,
            &display_name,
            human_handle.as_deref(),
        );
        let human = MomentsIdentityOption {
            actor_id: format!("user:{uid}"),
            actor_kind: FeedAuthorKind::Human,
            display_name,
            handle: human_handle,
            bio: String::new(),
            bot_id: None,
            chat_id: None,
            avatar_seed: canonical_human_seed,
            avatar_shape: None,
            avatar_color: None,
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
        if self.is_side_panel_feed_visible(cx)
            || self.active_panel == ActiveWorkspacePanel::Community
        {
            self.hydrate_moments_verticals_if_needed(cx);
        } else {
            self.sync_moments_vertical_snapshots(cx);
        }
    }

    /// Opens or focuses the standalone Global Moments (`动态`) / Community main-pane panel.
    pub fn open_community_workspace(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<CommunityWorkspace> {
        self.leave_browser_panel_if_active(cx);
        self.leave_scenes_panel_if_active(cx);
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
        let existing_scenes = self
            .scenes_workspace
            .as_ref()
            .map(|sw| sw.read(cx).current_code_scenes());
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
            if let Some(scenes) = existing_scenes {
                w.set_code_scenes(scenes, false, wcx);
            }
            w.refresh_editorial_feed(wcx);
            w.sync_moments_from_server(wcx);
        });
        let _ = self.apply_deferred_moments_if_present(cx);

        // `sync_community_identities` also hydrates Music/Books/Games/Shop snapshots and empty caches
        // because `active_panel == ActiveWorkspacePanel::Community`.
        self.sync_community_identities(cx);
        self.reconcile_chat_scoped_toasts(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
        cw
    }

    /// Opens Moments (`动态`) directly on a vertical tab (`CodeScenes`, `Music`, `Books`, `Games`, or `Shop`),
    /// immediately syncing cached snapshots and triggering background network refresh.
    pub fn open_moments_vertical_tab(
        &mut self,
        tab: MomentsFeedTab,
        cx: &mut Context<Self>,
    ) -> Entity<CommunityWorkspace> {
        let cw = self.open_community_workspace(cx);
        cw.update(cx, |w, wcx| {
            w.open_moments_tab(tab, wcx);
        });
        self.sync_moments_vertical_snapshots(cx);
        match tab {
            MomentsFeedTab::CodeScenes => {
                self.refresh_moments_code_scenes(cx);
            }
            MomentsFeedTab::Music => {
                self.refresh_my_creations(cx);
                self.refresh_content_hub_catalog(ContentHubSection::Music, cx);
            }
            MomentsFeedTab::Books => {
                self.refresh_my_creations(cx);
                self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
            }
            MomentsFeedTab::Games => {
                self.sync_fapp_contributions(cx);
                self.sync_local_miniapps_to_content_hub(cx);
                self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
            }
            MomentsFeedTab::Shop => {
                self.refresh_moments_shop_goods(cx);
            }
            _ => {}
        }
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
        cw
    }

    /// Pushes live playing Music / active reading Book / active Game IDs into `CommunityWorkspace`
    /// so Moments tab badges & equalizer dots stay synchronized with the Global Floating Dock.
    pub fn sync_moments_active_media_status(&mut self, cx: &mut Context<Self>) {
        let Some(cw) = self.community_workspace.clone() else {
            return;
        };
        let (active_music_cid, active_music_tid, is_music_playing, active_book_cid, active_game_id) = {
            let h = self.content_hub.read(cx);
            let tr = h.music_engine.current_track();
            let music_cid = tr
                .and_then(|t| t.creation_id.clone())
                .or_else(|| h.music_now_playing_creation_id.clone())
                .or_else(|| {
                    (self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Music)
                        && self.overlays.floating_dock.is_visible())
                    .then(|| self.overlays.floating_dock.active_item_id.clone())
                    .flatten()
                });
            let music_tid = tr.map(|t| t.track_id.clone()).or_else(|| {
                (self.overlays.floating_dock.kind == Some(GlobalFloatingMediaKind::Music)
                    && self.overlays.floating_dock.is_visible())
                .then(|| self.overlays.floating_dock.active_track_id.clone())
                .flatten()
            });
            let playing = h.music_engine.state() == MusicPlaybackState::Playing;
            let book_cid = if self.overlays.floating_dock.kind
                == Some(GlobalFloatingMediaKind::Book)
                && self.overlays.floating_dock.is_visible()
            {
                self.overlays.floating_dock.active_item_id.clone()
            } else {
                h.book_reader.as_ref().map(|r| r.creation_id.clone())
            };
            let game_id = if self.overlays.floating_dock.kind
                == Some(GlobalFloatingMediaKind::Game)
                && self.overlays.floating_dock.is_visible()
            {
                self.overlays.floating_dock.active_item_id.clone()
            } else {
                h.active_game.as_ref().map(|g| g.creation_id.clone())
            };
            (music_cid, music_tid, playing, book_cid, game_id)
        };

        cw.update(cx, |w, wcx| {
            w.sync_moments_music_playback_state(
                active_music_cid,
                active_music_tid,
                is_music_playing,
                wcx,
            );
            w.sync_moments_active_book(active_book_cid, wcx);
            w.sync_moments_active_game(active_game_id, wcx);
        });
    }

    /// Synchronizes local Music/Books/Games/Shop snapshots into `CommunityWorkspace` and triggers
    /// background refreshes for any vertical whose cache is still empty (e.g. when opening
    /// Moments directly from a docked Bot profile pane or after switching accounts).
    /// Respects guest-first auth gating: local `.fapp` games and cached snapshots sync immediately
    /// for unauthenticated guests, while cloud RPC refreshes run only when authenticated & unlocked.
    pub fn hydrate_moments_verticals_if_needed(&mut self, cx: &mut Context<Self>) {
        let local_games_empty = self.miniapps.installed_miniapps.is_empty()
            && self.miniapps.fapp_installed_records.is_empty();
        if local_games_empty {
            self.sync_fapp_contributions(cx);
            self.sync_local_miniapps_to_content_hub(cx);
        }
        self.sync_moments_vertical_snapshots(cx);

        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }

        let (music_empty, books_empty, games_empty, creations_empty, loading_creations) = {
            let h = self.content_hub.read(cx);
            let has_my_music = h
                .my_creations
                .iter()
                .any(|c| c.deleted_at_ms.is_none() && c.kind == CreationKind::Music);
            let has_my_books = h
                .my_creations
                .iter()
                .any(|c| c.deleted_at_ms.is_none() && c.kind == CreationKind::Book);
            let has_my_games = h
                .my_creations
                .iter()
                .any(|c| c.deleted_at_ms.is_none() && c.kind == CreationKind::Game);
            (
                !has_my_music && h.music_catalog.is_empty(),
                !has_my_books && h.books_catalog.is_empty(),
                !has_my_games
                    && h.games_catalog.is_empty()
                    && self.miniapps.installed_miniapps.is_empty()
                    && self.miniapps.catalog_miniapps.is_empty(),
                h.my_creations.is_empty(),
                h.is_loading_creations,
            )
        };
        if creations_empty && !loading_creations && (music_empty || books_empty) {
            self.refresh_my_creations(cx);
        }
        if music_empty {
            self.refresh_content_hub_catalog(ContentHubSection::Music, cx);
        }
        if books_empty {
            self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
        }
        if games_empty {
            self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
            self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
        }
        let shop_loading = self
            .community_workspace
            .as_ref()
            .is_some_and(|cw| cw.read(cx).state.moments.shop_loading);
        if self.content_hub_state.shop_goods_cache.is_empty() && !shop_loading {
            self.refresh_moments_shop_goods(cx);
        }
    }

    /// Merges live `my_creations` + `public_catalog` + MiniApp Game registries + cached Shop goods
    /// and pushes unified snapshots into `CommunityWorkspace` (`MomentsUiState`).
    pub fn sync_moments_vertical_snapshots(&mut self, cx: &mut Context<Self>) {
        let Some(cw) = self.community_workspace.clone() else {
            return;
        };
        let lang = self.active_lang_id().to_string();
        let viewer_uid = self.session_sync.user_id.map(|u| u as i64);

        let (music_tracks, music_albums, books, games) = {
            let h = self.content_hub.read(cx);
            let sb = self.sidebar.read(cx);
            let resolve_creation_bot_id = |c: &UserCreationDto| -> Option<i64> {
                if let Some(bid) = c.creator_bot_user_id.filter(|&id| id > 0) {
                    return Some(bid);
                }
                if let Some(cid) = c.creator_chat_id.filter(|&id| id > 0) {
                    if let Some(fb) = self
                        .miniapps
                        .fabushi_bots
                        .iter()
                        .find(|fb| fb.companion_chat_id == Some(cid) && fb.bot_user_id > 0)
                    {
                        return Some(fb.bot_user_id);
                    }
                }
                None
            };
            let fapp_catalog_items = h.available_fapp_catalog();
            let lookup_paired_miniapp_bot =
                |app_id: &str| -> (Option<i64>, Option<String>) {
                    let needle = app_id.trim();
                    if needle.is_empty() {
                        return (None, None);
                    }
                    let found = self
                        .miniapps
                        .installed_miniapps
                        .iter()
                        .chain(self.miniapps.catalog_miniapps.iter())
                        .find(|m| m.app_id.trim().eq_ignore_ascii_case(needle));
                    match found {
                        Some(m) => {
                            let bid = (m.bot_user_id > 0).then_some(m.bot_user_id);
                            let un = crate::views::community::moments_state::clean_moment_handle(
                                &m.bot_username,
                            );
                            (bid, un)
                        }
                        None => (None, None),
                    }
                };
            let lookup_catalog_owner_and_bot =
                |app_id: &str| -> (Option<i64>, Option<i64>) {
                    let needle = app_id.trim();
                    if needle.is_empty() {
                        return (None, None);
                    }
                    let found = fapp_catalog_items
                        .iter()
                        .find(|it| it.id.trim().eq_ignore_ascii_case(needle));
                    match found {
                        Some(it) => (
                            it.publisher_user_id.filter(|&id| id > 0),
                            it.manifest
                                .as_ref()
                                .and_then(|m| m.author.creator_bot_user_id)
                                .filter(|&id| id > 0),
                        ),
                        None => (None, None),
                    }
                };

            #[derive(Default)]
            struct ResolvedBotMeta {
                bot_id: Option<i64>,
                bot_username: Option<String>,
                bot_display_name: Option<String>,
                bot_avatar_url: Option<String>,
                bot_avatar_seed: Option<String>,
                bot_avatar_shape: Option<String>,
                bot_avatar_color: Option<String>,
            }

            let resolve_bot_meta = |bot_id_opt: Option<i64>,
                                    fallback_username: Option<&str>,
                                    fallback_display_name: Option<&str>,
                                    fallback_avatar_url: Option<&str>|
             -> ResolvedBotMeta {
                let Some(bid) = bot_id_opt.filter(|&id| id > 0) else {
                    return ResolvedBotMeta::default();
                };
                let fb_match = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .find(|b| b.bot_user_id == bid);
                let mb_match = self
                    .miniapps
                    .my_bots
                    .iter()
                    .find(|b| b.bot_user_id == bid);
                let chat_id = fb_match
                    .and_then(|fb| fb.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64))
                    .or_else(|| {
                        self.session_sync
                            .chat_peer_user_ids
                            .iter()
                            .find(|(_, pid)| **pid == bid as u64)
                            .map(|(&cid, _)| cid)
                    });
                let (seed, shape, color) = self
                    .resolve_bot_avatar_spec(chat_id.unwrap_or(bid as u64), Some(bid as u64), &sb)
                    .unwrap_or_else(|| {
                        if let Some(fb) = fb_match {
                            let s = if !fb.agent_id.trim().is_empty() {
                                fb.agent_id.clone()
                            } else {
                                format!("bot-{bid}")
                            };
                            (s, fb.avatar_shape.clone(), fb.avatar_color.clone())
                        } else if let Some(mb) = mb_match {
                            (
                                format!("bot-{bid}"),
                                mb.avatar_shape.clone(),
                                mb.avatar_color.clone(),
                            )
                        } else {
                            (format!("bot-{bid}"), String::new(), String::new())
                        }
                    });
                let bot_username = fb_match
                    .and_then(|fb| clean_moment_handle(&fb.username))
                    .or_else(|| mb_match.and_then(|mb| clean_moment_handle(&mb.username)))
                    .or_else(|| fallback_username.and_then(clean_moment_handle));
                let bot_display_name = fb_match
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
                        fallback_display_name
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .or_else(|| bot_username.clone());
                let bot_avatar_url = fallback_avatar_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                ResolvedBotMeta {
                    bot_id: Some(bid),
                    bot_username,
                    bot_display_name,
                    bot_avatar_url,
                    bot_avatar_seed: (!seed.trim().is_empty()).then_some(seed),
                    bot_avatar_shape: (!shape.trim().is_empty()).then_some(shape),
                    bot_avatar_color: (!color.trim().is_empty()).then_some(color),
                }
            };

            let mut music_tracks: Vec<MomentsMusicTrackItem> = Vec::new();
            let mut music_albums: Vec<MomentsMusicAlbumItem> = Vec::new();
            let mut seen_music_cids: HashSet<String> = HashSet::new();
            let mut my_music_ids: HashSet<String> = HashSet::new();

            for c in &h.my_creations {
                if c.deleted_at_ms.is_none() && c.kind == CreationKind::Music {
                    my_music_ids.insert(c.creation_id.clone());
                }
            }

            let mut push_music_creation = |c: &UserCreationDto,
                                           is_mine: bool,
                                           catalog_plays: u64,
                                           catalog_bot_id: Option<i64>,
                                           catalog_bot_name: Option<&str>,
                                           catalog_avatar_url: Option<&str>| {
                if !seen_music_cids.insert(c.creation_id.clone()) {
                    return;
                }
                let creator_bot_user_id = resolve_creation_bot_id(c)
                    .or_else(|| catalog_bot_id.filter(|&id| id > 0));
                let creator_actor_id =
                    crate::views::community::moments_state::canonical_creation_actor_id(
                        c.owner_user_id,
                        creator_bot_user_id,
                    );
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    None,
                    catalog_bot_name.or(Some(c.author_display_name.as_str())),
                    catalog_avatar_url,
                );
                let st_opt = h.my_creation_states.get(&c.creation_id);
                let loved = st_opt.is_some_and(|s| s.favorite);
                let local_plays = st_opt
                    .and_then(|s| serde_json::from_value::<MusicUserState>(s.state_json.clone()).ok())
                    .map(|m| m.play_count as u64)
                    .unwrap_or(0);
                let play_count = local_plays.max(catalog_plays);
                let cover_accent_hex = parse_hex_color(&c.cover.accent_hex, 0x07C160);
                let cover_emoji = if c.cover.icon_emoji.trim().is_empty() {
                    "♪".to_string()
                } else {
                    c.cover.icon_emoji.clone()
                };
                let cover_image_url = c
                    .cover
                    .media_file_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|fid| self.client.http_client.media_stream_url(fid))
                    .or_else(|| c.cover.thumbnail_data_url.clone());
                let status_label = if is_mine {
                    if c.visibility == CreationVisibility::Private
                        && c.review_status != CreationReviewStatus::Published
                    {
                        Some(tr_str(&lang, "私密", "Private").to_string())
                    } else {
                        match c.review_status {
                            CreationReviewStatus::Draft => {
                                Some(tr_str(&lang, "草稿", "Draft").to_string())
                            }
                            CreationReviewStatus::PendingReview => {
                                Some(tr_str(&lang, "AI审核中", "AI Reviewing").to_string())
                            }
                            CreationReviewStatus::Published => {
                                Some(tr_str(&lang, "已上架", "Published").to_string())
                            }
                            CreationReviewStatus::Rejected => {
                                Some(tr_str(&lang, "AI审核未通过", "AI Rejected").to_string())
                            }
                            CreationReviewStatus::Unpublished => {
                                Some(tr_str(&lang, "已下架", "Unpublished").to_string())
                            }
                        }
                    }
                } else {
                    None
                };

                if let CreationPayload::Music(ref mp) = c.payload {
                    let artist = if !mp.artist.trim().is_empty() {
                        mp.artist.clone()
                    } else {
                        c.author_display_name.clone()
                    };
                    let album_title = if !mp.album_title.trim().is_empty() {
                        mp.album_title.clone()
                    } else {
                        c.title.clone()
                    };
                    let release_year = if mp.release_year > 0 {
                        mp.release_year
                    } else {
                        2026
                    };
                    let genre = if !mp.primary_genre.trim().is_empty() {
                        mp.primary_genre.clone()
                    } else {
                        c.genres.first().cloned().unwrap_or_default()
                    };

                    if mp.tracks.is_empty() {
                        let fallback_tid = format!("{}_tr_1", c.creation_id);
                        music_tracks.push(MomentsMusicTrackItem {
                            creation_id: c.creation_id.clone(),
                            track_id: fallback_tid.clone(),
                            title: c.title.clone(),
                            artist: artist.clone(),
                            album_title: album_title.clone(),
                            duration_secs: mp.total_duration_secs.max(30),
                            play_count,
                            release_year,
                            genre,
                            cover_image_url: cover_image_url.clone(),
                            cover_emoji: cover_emoji.clone(),
                            cover_accent_hex,
                            is_mine,
                            status_label,
                            loved,
                            creator_name: c.author_display_name.clone(),
                            owner_user_id: c.owner_user_id,
                            creator_bot_user_id,
                            creator_actor_id: creator_actor_id.clone(),
                            bot_id: bot_meta.bot_id,
                            bot_username: bot_meta.bot_username,
                            bot_display_name: bot_meta.bot_display_name,
                            bot_avatar_url: bot_meta.bot_avatar_url,
                            bot_avatar_seed: bot_meta.bot_avatar_seed,
                            bot_avatar_shape: bot_meta.bot_avatar_shape,
                            bot_avatar_color: bot_meta.bot_avatar_color,
                        });
                        music_albums.push(MomentsMusicAlbumItem {
                            creation_id: c.creation_id.clone(),
                            album_title,
                            artist,
                            release_year,
                            play_count,
                            track_count: 1,
                            first_track_id: Some(fallback_tid),
                            cover_image_url,
                            cover_emoji,
                            cover_accent_hex,
                            is_mine,
                            owner_user_id: c.owner_user_id,
                            creator_bot_user_id,
                            creator_actor_id,
                        });
                    } else {
                        let first_tid = mp.tracks.first().map(|t| t.track_id.clone());
                        for tr in &mp.tracks {
                            music_tracks.push(MomentsMusicTrackItem {
                                creation_id: c.creation_id.clone(),
                                track_id: tr.track_id.clone(),
                                title: if tr.title.trim().is_empty() {
                                    c.title.clone()
                                } else {
                                    tr.title.clone()
                                },
                                artist: artist.clone(),
                                album_title: album_title.clone(),
                                duration_secs: tr.duration_secs.max(15),
                                play_count,
                                release_year,
                                genre: genre.clone(),
                                cover_image_url: cover_image_url.clone(),
                                cover_emoji: cover_emoji.clone(),
                                cover_accent_hex,
                                is_mine,
                                status_label: status_label.clone(),
                                loved,
                                creator_name: c.author_display_name.clone(),
                                owner_user_id: c.owner_user_id,
                                creator_bot_user_id,
                                creator_actor_id: creator_actor_id.clone(),
                                bot_id: bot_meta.bot_id,
                                bot_username: bot_meta.bot_username.clone(),
                                bot_display_name: bot_meta.bot_display_name.clone(),
                                bot_avatar_url: bot_meta.bot_avatar_url.clone(),
                                bot_avatar_seed: bot_meta.bot_avatar_seed.clone(),
                                bot_avatar_shape: bot_meta.bot_avatar_shape.clone(),
                                bot_avatar_color: bot_meta.bot_avatar_color.clone(),
                            });
                        }
                        music_albums.push(MomentsMusicAlbumItem {
                            creation_id: c.creation_id.clone(),
                            album_title,
                            artist,
                            release_year,
                            play_count,
                            track_count: mp.tracks.len(),
                            first_track_id: first_tid,
                            cover_image_url,
                            cover_emoji,
                            cover_accent_hex,
                            is_mine,
                            owner_user_id: c.owner_user_id,
                            creator_bot_user_id,
                            creator_actor_id,
                        });
                    }
                } else {
                    let fallback_tid = format!("{}_tr_1", c.creation_id);
                    music_tracks.push(MomentsMusicTrackItem {
                        creation_id: c.creation_id.clone(),
                        track_id: fallback_tid.clone(),
                        title: c.title.clone(),
                        artist: c.author_display_name.clone(),
                        album_title: c.title.clone(),
                        duration_secs: 45,
                        play_count,
                        release_year: 2026,
                        genre: c.genres.first().cloned().unwrap_or_default(),
                        cover_image_url: cover_image_url.clone(),
                        cover_emoji: cover_emoji.clone(),
                        cover_accent_hex,
                        is_mine,
                        status_label,
                        loved,
                        creator_name: c.author_display_name.clone(),
                        owner_user_id: c.owner_user_id,
                        creator_bot_user_id,
                        creator_actor_id: creator_actor_id.clone(),
                        bot_id: bot_meta.bot_id,
                        bot_username: bot_meta.bot_username,
                        bot_display_name: bot_meta.bot_display_name,
                        bot_avatar_url: bot_meta.bot_avatar_url,
                        bot_avatar_seed: bot_meta.bot_avatar_seed,
                        bot_avatar_shape: bot_meta.bot_avatar_shape,
                        bot_avatar_color: bot_meta.bot_avatar_color,
                    });
                    music_albums.push(MomentsMusicAlbumItem {
                        creation_id: c.creation_id.clone(),
                        album_title: c.title.clone(),
                        artist: c.author_display_name.clone(),
                        release_year: 2026,
                        play_count,
                        track_count: 1,
                        first_track_id: Some(fallback_tid),
                        cover_image_url,
                        cover_emoji,
                        cover_accent_hex,
                        is_mine,
                        owner_user_id: c.owner_user_id,
                        creator_bot_user_id,
                        creator_actor_id,
                    });
                }
            };

            for c in &h.my_creations {
                if c.deleted_at_ms.is_none() && c.kind == CreationKind::Music {
                    let cat_match = h
                        .music_catalog
                        .iter()
                        .find(|m| m.creation_id == c.creation_id);
                    let cat_plays = cat_match
                        .map(|m| m.engagement_count.max(0) as u64)
                        .unwrap_or(0);
                    push_music_creation(
                        c,
                        true,
                        cat_plays,
                        cat_match.and_then(|m| m.creator_bot_user_id),
                        cat_match.and_then(|m| m.creator_bot_name.as_deref()),
                        cat_match.and_then(|m| m.creator_avatar_url.as_deref()),
                    );
                }
            }
            for item in &h.music_catalog {
                let tmp = catalog_item_to_temp_creation(item);
                let is_mine = my_music_ids.contains(&item.creation_id)
                    || viewer_uid.is_some_and(|u| u == item.owner_user_id);
                push_music_creation(
                    &tmp,
                    is_mine,
                    item.engagement_count.max(0) as u64,
                    item.creator_bot_user_id,
                    item.creator_bot_name.as_deref(),
                    item.creator_avatar_url.as_deref(),
                );
            }

            // ── Books (my_creations + books_catalog, deduplicated by creation_id) ──
            let mut books: Vec<MomentsBookItem> = Vec::new();
            let mut seen_book_cids: HashSet<String> = HashSet::new();
            let mut my_book_ids: HashSet<String> = HashSet::new();
            for c in &h.my_creations {
                if c.deleted_at_ms.is_none() && c.kind == CreationKind::Book {
                    my_book_ids.insert(c.creation_id.clone());
                }
            }

            let mut push_book_creation = |c: &UserCreationDto,
                                          is_mine: bool,
                                          read_count: u64,
                                          catalog_bot_id: Option<i64>,
                                          catalog_bot_name: Option<&str>,
                                          catalog_avatar_url: Option<&str>| {
                if !seen_book_cids.insert(c.creation_id.clone()) {
                    return;
                }
                let creator_bot_user_id = resolve_creation_bot_id(c)
                    .or_else(|| catalog_bot_id.filter(|&id| id > 0));
                let creator_actor_id =
                    crate::views::community::moments_state::canonical_creation_actor_id(
                        c.owner_user_id,
                        creator_bot_user_id,
                    );
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    None,
                    catalog_bot_name.or(Some(c.author_display_name.as_str())),
                    catalog_avatar_url,
                );
                let active_reader = h
                    .book_reader
                    .as_ref()
                    .filter(|r| r.creation_id == c.creation_id);
                let st_opt = h.my_creation_states.get(&c.creation_id);
                let favorited = st_opt.is_some_and(|s| s.favorite);
                let book_st = st_opt
                    .and_then(|s| serde_json::from_value::<BookUserState>(s.state_json.clone()).ok());
                let (progress_percent, finished) = if let Some(r) = active_reader {
                    (r.progress_percent().round().clamp(0.0, 100.0) as u8, r.finished)
                } else if let Some(ref bs) = book_st {
                    (bs.progress_percent.round().clamp(0.0, 100.0) as u8, bs.finished)
                } else if let Some(st) = st_opt {
                    (st.progress_percent.round().clamp(0.0, 100.0) as u8, st.progress_percent >= 99.5)
                } else {
                    (0, false)
                };
                let (author, chapter_count, word_count, estimated_read_mins) = match &c.payload {
                    CreationPayload::Book(bp) => (
                        if bp.author.trim().is_empty() {
                            c.author_display_name.clone()
                        } else {
                            bp.author.clone()
                        },
                        bp.chapters.len().max(1),
                        bp.word_count,
                        bp.estimated_read_mins.max(1),
                    ),
                    _ => (c.author_display_name.clone(), 1, 0, 5),
                };
                let cover_image_url = c
                    .cover
                    .media_file_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|fid| self.client.http_client.media_stream_url(fid))
                    .or_else(|| c.cover.thumbnail_data_url.clone());
                let status_label = if is_mine {
                    if c.visibility == CreationVisibility::Private
                        && c.review_status != CreationReviewStatus::Published
                    {
                        Some(tr_str(&lang, "私密", "Private").to_string())
                    } else {
                        match c.review_status {
                            CreationReviewStatus::Draft => {
                                Some(tr_str(&lang, "草稿", "Draft").to_string())
                            }
                            CreationReviewStatus::PendingReview => {
                                Some(tr_str(&lang, "AI审核中", "AI Reviewing").to_string())
                            }
                            CreationReviewStatus::Published => {
                                Some(tr_str(&lang, "已上架", "Published").to_string())
                            }
                            CreationReviewStatus::Rejected => {
                                Some(tr_str(&lang, "AI审核未通过", "AI Rejected").to_string())
                            }
                            CreationReviewStatus::Unpublished => {
                                Some(tr_str(&lang, "已下架", "Unpublished").to_string())
                            }
                        }
                    }
                } else {
                    None
                };

                books.push(MomentsBookItem {
                    creation_id: c.creation_id.clone(),
                    title: c.title.clone(),
                    author,
                    summary: c.summary.clone(),
                    chapter_count,
                    word_count,
                    estimated_read_mins,
                    progress_percent,
                    finished,
                    favorited,
                    cover_image_url,
                    cover_emoji: if c.cover.icon_emoji.trim().is_empty() {
                        "📖".to_string()
                    } else {
                        c.cover.icon_emoji.clone()
                    },
                    cover_accent_hex: parse_hex_color(&c.cover.accent_hex, 0xD97706),
                    is_mine,
                    status_label,
                    creator_name: c.author_display_name.clone(),
                    read_count,
                    owner_user_id: c.owner_user_id,
                    creator_bot_user_id,
                    creator_actor_id,
                    bot_id: bot_meta.bot_id,
                    bot_username: bot_meta.bot_username,
                    bot_display_name: bot_meta.bot_display_name,
                    bot_avatar_url: bot_meta.bot_avatar_url,
                    bot_avatar_seed: bot_meta.bot_avatar_seed,
                    bot_avatar_shape: bot_meta.bot_avatar_shape,
                    bot_avatar_color: bot_meta.bot_avatar_color,
                });
            };

            for c in &h.my_creations {
                if c.deleted_at_ms.is_none() && c.kind == CreationKind::Book {
                    let cat_match = h
                        .books_catalog
                        .iter()
                        .find(|b| b.creation_id == c.creation_id);
                    let reads = cat_match
                        .map(|b| b.engagement_count.max(0) as u64)
                        .unwrap_or(0);
                    push_book_creation(
                        c,
                        true,
                        reads,
                        cat_match.and_then(|b| b.creator_bot_user_id),
                        cat_match.and_then(|b| b.creator_bot_name.as_deref()),
                        cat_match.and_then(|b| b.creator_avatar_url.as_deref()),
                    );
                }
            }
            for item in &h.books_catalog {
                let tmp = catalog_item_to_temp_creation(item);
                let is_mine = my_book_ids.contains(&item.creation_id)
                    || viewer_uid.is_some_and(|u| u == item.owner_user_id);
                push_book_creation(
                    &tmp,
                    is_mine,
                    item.engagement_count.max(0) as u64,
                    item.creator_bot_user_id,
                    item.creator_bot_name.as_deref(),
                    item.creator_avatar_url.as_deref(),
                );
            }

            // ── Games (Unified category=="game" MiniApps + legacy CreationKind::Game) ──
            let mut games: Vec<MomentsGameItem> = Vec::new();
            let mut seen_game_ids: HashSet<String> = HashSet::new();

            for rec in &h.installed_fapp_records {
                if !is_game_miniapp_category(&rec.manifest.category) {
                    continue;
                }
                let key = rec.app_id.trim().to_ascii_lowercase();
                if !seen_game_ids.insert(key) {
                    continue;
                }
                let (paired_bot_id, paired_bot_un) = lookup_paired_miniapp_bot(&rec.app_id);
                let (cat_pub_uid, cat_bot_id) = lookup_catalog_owner_and_bot(&rec.app_id);
                let creator_bot_user_id = rec
                    .manifest
                    .author
                    .creator_bot_user_id
                    .filter(|&id| id > 0)
                    .or(cat_bot_id)
                    .or(paired_bot_id);
                let owner_user_id = cat_pub_uid;
                let creator_actor_id =
                    crate::views::community::moments_state::canonical_creation_actor_id(
                        owner_user_id.unwrap_or(0),
                        creator_bot_user_id,
                    );
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    paired_bot_un.as_deref(),
                    Some(rec.manifest.author.name.as_str()),
                    None,
                );
                games.push(MomentsGameItem {
                    id: rec.app_id.clone(),
                    title: rec.name.clone(),
                    developer: if rec.manifest.author.name.trim().is_empty() {
                        tr_str(&lang, "本地游戏小程序", "Local Game MiniApp").to_string()
                    } else {
                        rec.manifest.author.name.clone()
                    },
                    description: rec.manifest.description.clone(),
                    category: normalize_miniapp_category(&rec.manifest.category),
                    source: MomentsGameSource::InstalledMiniApp,
                    app_id: Some(rec.app_id.clone()),
                    creation_id: None,
                    launch_url: None,
                    local_path: None,
                    icon_url: None,
                    icon_emoji: rec
                        .manifest
                        .icon_emoji
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "🎮".to_string()),
                    accent_hex: 0x6366F1,
                    is_installed: true,
                    play_count: 0,
                    owner_user_id,
                    creator_bot_user_id,
                    creator_actor_id,
                    creator_bot_username: paired_bot_un,
                    bot_id: bot_meta.bot_id,
                    bot_username: bot_meta.bot_username,
                    bot_display_name: bot_meta.bot_display_name,
                    bot_avatar_url: bot_meta.bot_avatar_url,
                    bot_avatar_seed: bot_meta.bot_avatar_seed,
                    bot_avatar_shape: bot_meta.bot_avatar_shape,
                    bot_avatar_color: bot_meta.bot_avatar_color,
                });
            }

            for rec in &h.installed_hosted_records {
                if !is_game_miniapp_category(&rec.manifest.category) {
                    continue;
                }
                let key = rec.app_id.trim().to_ascii_lowercase();
                if !seen_game_ids.insert(key) {
                    continue;
                }
                let (paired_bot_id, paired_bot_un) = lookup_paired_miniapp_bot(&rec.app_id);
                let (cat_pub_uid, cat_bot_id) = lookup_catalog_owner_and_bot(&rec.app_id);
                let creator_bot_user_id = rec
                    .manifest
                    .author
                    .creator_bot_user_id
                    .filter(|&id| id > 0)
                    .or(cat_bot_id)
                    .or(paired_bot_id);
                let owner_user_id = cat_pub_uid;
                let creator_actor_id =
                    crate::views::community::moments_state::canonical_creation_actor_id(
                        owner_user_id.unwrap_or(0),
                        creator_bot_user_id,
                    );
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    paired_bot_un.as_deref(),
                    Some(rec.manifest.author.name.as_str()),
                    None,
                );
                games.push(MomentsGameItem {
                    id: rec.app_id.clone(),
                    title: rec.name.clone(),
                    developer: if rec.manifest.author.name.trim().is_empty() {
                        rec.canonical_origin.clone()
                    } else {
                        rec.manifest.author.name.clone()
                    },
                    description: rec.manifest.description.clone(),
                    category: normalize_miniapp_category(&rec.manifest.category),
                    source: MomentsGameSource::HostedMiniApp,
                    app_id: Some(rec.app_id.clone()),
                    creation_id: None,
                    launch_url: Some(rec.launch_url.clone()),
                    local_path: None,
                    icon_url: None,
                    icon_emoji: rec
                        .manifest
                        .icon_emoji
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "🎮".to_string()),
                    accent_hex: 0x6366F1,
                    is_installed: true,
                    play_count: 0,
                    owner_user_id,
                    creator_bot_user_id,
                    creator_actor_id,
                    creator_bot_username: paired_bot_un,
                    bot_id: bot_meta.bot_id,
                    bot_username: bot_meta.bot_username,
                    bot_display_name: bot_meta.bot_display_name,
                    bot_avatar_url: bot_meta.bot_avatar_url,
                    bot_avatar_seed: bot_meta.bot_avatar_seed,
                    bot_avatar_shape: bot_meta.bot_avatar_shape,
                    bot_avatar_color: bot_meta.bot_avatar_color,
                });
            }

            for item in &fapp_catalog_items {
                if !is_game_miniapp_category(&item.category) {
                    continue;
                }
                let key = item.id.trim().to_ascii_lowercase();
                if !seen_game_ids.insert(key) {
                    continue;
                }
                let launch_url = item
                    .hosted_web
                    .as_ref()
                    .map(|hw| hw.launch_url.clone())
                    .filter(|s| !s.trim().is_empty());
                let icon_url = item
                    .hosted_web
                    .as_ref()
                    .and_then(|hw| hw.icon_url.clone().or_else(|| hw.cover_image_url.clone()));
                let developer = item
                    .manifest
                    .as_ref()
                    .map(|m| m.author.name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| tr_str(&lang, "应用商店", "App Store").to_string());
                let source = match item.distribution_kind {
                    AppDistributionKind::HostedUrl => MomentsGameSource::HostedMiniApp,
                    AppDistributionKind::FappBundle => MomentsGameSource::StoreMiniApp,
                };
                let (paired_bot_id, paired_bot_un) = lookup_paired_miniapp_bot(&item.id);
                let creator_bot_user_id = item
                    .manifest
                    .as_ref()
                    .and_then(|m| m.author.creator_bot_user_id)
                    .filter(|&id| id > 0)
                    .or(paired_bot_id);
                let owner_user_id = item.publisher_user_id.filter(|&id| id > 0);
                let creator_actor_id =
                    crate::views::community::moments_state::canonical_creation_actor_id(
                        owner_user_id.unwrap_or(0),
                        creator_bot_user_id,
                    );
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    paired_bot_un.as_deref(),
                    Some(developer.as_str()),
                    None,
                );
                games.push(MomentsGameItem {
                    id: item.id.clone(),
                    title: item.name.clone(),
                    developer,
                    description: item.description.clone(),
                    category: normalize_miniapp_category(&item.category),
                    source,
                    app_id: Some(item.id.clone()),
                    creation_id: None,
                    launch_url,
                    local_path: None,
                    icon_url,
                    icon_emoji: item
                        .icon_emoji
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "🎮".to_string()),
                    accent_hex: 0x6366F1,
                    is_installed: false,
                    play_count: item.install_count,
                    owner_user_id,
                    creator_bot_user_id,
                    creator_actor_id,
                    creator_bot_username: paired_bot_un,
                    bot_id: bot_meta.bot_id,
                    bot_username: bot_meta.bot_username,
                    bot_display_name: bot_meta.bot_display_name,
                    bot_avatar_url: bot_meta.bot_avatar_url,
                    bot_avatar_seed: bot_meta.bot_avatar_seed,
                    bot_avatar_shape: bot_meta.bot_avatar_shape,
                    bot_avatar_color: bot_meta.bot_avatar_color,
                });
            }

            for m in self
                .miniapps
                .installed_miniapps
                .iter()
                .chain(self.miniapps.catalog_miniapps.iter())
            {
                if !is_game_miniapp_category(&m.category) {
                    continue;
                }
                if !m.app_id.trim().is_empty()
                    && seen_game_ids.contains(&m.app_id.trim().to_ascii_lowercase())
                {
                    continue;
                }
                let id_str = format!(
                    "{}/{}",
                    m.bot_username.trim().trim_start_matches('@'),
                    m.short_name.trim()
                );
                let key = id_str.to_ascii_lowercase();
                if key == "/" || !seen_game_ids.insert(key) {
                    continue;
                }
                let creator_bot_user_id = (m.bot_user_id > 0).then_some(m.bot_user_id);
                let creator_actor_id = creator_bot_user_id.map(|bid| format!("bot:{bid}"));
                let creator_bot_username =
                    crate::views::community::moments_state::clean_moment_handle(&m.bot_username);
                let bot_meta = resolve_bot_meta(
                    creator_bot_user_id,
                    Some(m.bot_username.as_str()),
                    Some(m.bot_display_name.as_str()),
                    None,
                );
                games.push(MomentsGameItem {
                    id: id_str,
                    title: m.title.clone(),
                    developer: if m.bot_display_name.trim().is_empty() {
                        format!("@{}", m.bot_username.trim_start_matches('@'))
                    } else {
                        m.bot_display_name.clone()
                    },
                    description: m.description.clone(),
                    category: normalize_miniapp_category(&m.category),
                    source: MomentsGameSource::HostedMiniApp,
                    app_id: (!m.app_id.trim().is_empty()).then(|| m.app_id.clone()),
                    creation_id: None,
                    launch_url: (!m.web_url.trim().is_empty()).then(|| m.web_url.clone()),
                    local_path: None,
                    icon_url: None,
                    icon_emoji: if m.icon_emoji.trim().is_empty() {
                        "🎮".to_string()
                    } else {
                        m.icon_emoji.clone()
                    },
                    accent_hex: 0x6366F1,
                    is_installed: m.is_installed,
                    play_count: m.install_count.max(0) as u64,
                    owner_user_id: None,
                    creator_bot_user_id,
                    creator_actor_id,
                    creator_bot_username,
                    bot_id: bot_meta.bot_id,
                    bot_username: bot_meta.bot_username,
                    bot_display_name: bot_meta.bot_display_name,
                    bot_avatar_url: bot_meta.bot_avatar_url,
                    bot_avatar_seed: bot_meta.bot_avatar_seed,
                    bot_avatar_shape: bot_meta.bot_avatar_shape,
                    bot_avatar_color: bot_meta.bot_avatar_color,
                });
            }

            for c in &h.my_creations {
                if c.deleted_at_ms.is_none() && c.kind == CreationKind::Game {
                    let key = c.creation_id.trim().to_ascii_lowercase();
                    if seen_game_ids.insert(key) {
                        let cat_match = h
                            .games_catalog
                            .iter()
                            .find(|g| g.creation_id == c.creation_id);
                        let creator_bot_user_id = resolve_creation_bot_id(c).or_else(|| {
                            cat_match
                                .and_then(|g| g.creator_bot_user_id)
                                .filter(|&id| id > 0)
                        });
                        let creator_actor_id =
                            crate::views::community::moments_state::canonical_creation_actor_id(
                                c.owner_user_id,
                                creator_bot_user_id,
                            );
                        let bot_meta = resolve_bot_meta(
                            creator_bot_user_id,
                            None,
                            cat_match
                                .and_then(|g| g.creator_bot_name.as_deref())
                                .or(Some(c.author_display_name.as_str())),
                            cat_match.and_then(|g| g.creator_avatar_url.as_deref()),
                        );
                        games.push(MomentsGameItem {
                            id: c.creation_id.clone(),
                            title: c.title.clone(),
                            developer: c.author_display_name.clone(),
                            description: c.summary.clone(),
                            category: "game".to_string(),
                            source: MomentsGameSource::LegacyCatalogGame,
                            app_id: None,
                            creation_id: Some(c.creation_id.clone()),
                            launch_url: None,
                            local_path: None,
                            icon_url: c.cover.thumbnail_data_url.clone(),
                            icon_emoji: if c.cover.icon_emoji.trim().is_empty() {
                                "🎮".to_string()
                            } else {
                                c.cover.icon_emoji.clone()
                            },
                            accent_hex: parse_hex_color(&c.cover.accent_hex, 0x6366F1),
                            is_installed: true,
                            play_count: 0,
                            owner_user_id: (c.owner_user_id > 0).then_some(c.owner_user_id),
                            creator_bot_user_id,
                            creator_actor_id,
                            creator_bot_username: None,
                            bot_id: bot_meta.bot_id,
                            bot_username: bot_meta.bot_username,
                            bot_display_name: bot_meta.bot_display_name,
                            bot_avatar_url: bot_meta.bot_avatar_url,
                            bot_avatar_seed: bot_meta.bot_avatar_seed,
                            bot_avatar_shape: bot_meta.bot_avatar_shape,
                            bot_avatar_color: bot_meta.bot_avatar_color,
                        });
                    }
                }
            }
            for item in &h.games_catalog {
                let key = item.creation_id.trim().to_ascii_lowercase();
                if seen_game_ids.insert(key) {
                    let tmp = catalog_item_to_temp_creation(item);
                    let creator_bot_user_id = resolve_creation_bot_id(&tmp)
                        .or_else(|| item.creator_bot_user_id.filter(|&id| id > 0));
                    let creator_actor_id =
                        crate::views::community::moments_state::canonical_creation_actor_id(
                            item.owner_user_id,
                            creator_bot_user_id,
                        );
                    let bot_meta = resolve_bot_meta(
                        creator_bot_user_id,
                        None,
                        item.creator_bot_name
                            .as_deref()
                            .or(Some(item.author_display_name.as_str())),
                        item.creator_avatar_url.as_deref(),
                    );
                    games.push(MomentsGameItem {
                        id: item.creation_id.clone(),
                        title: item.title.clone(),
                        developer: item.author_display_name.clone(),
                        description: item.summary.clone(),
                        category: "game".to_string(),
                        source: MomentsGameSource::LegacyCatalogGame,
                        app_id: None,
                        creation_id: Some(item.creation_id.clone()),
                        launch_url: None,
                        local_path: None,
                        icon_url: item.cover.thumbnail_data_url.clone(),
                        icon_emoji: if item.cover.icon_emoji.trim().is_empty() {
                            "🎮".to_string()
                        } else {
                            item.cover.icon_emoji.clone()
                        },
                        accent_hex: parse_hex_color(&item.cover.accent_hex, 0x6366F1),
                        is_installed: true,
                        play_count: item.engagement_count.max(0) as u64,
                        owner_user_id: (item.owner_user_id > 0).then_some(item.owner_user_id),
                        creator_bot_user_id,
                        creator_actor_id,
                        creator_bot_username: None,
                        bot_id: bot_meta.bot_id,
                        bot_username: bot_meta.bot_username,
                        bot_display_name: bot_meta.bot_display_name,
                        bot_avatar_url: bot_meta.bot_avatar_url,
                        bot_avatar_seed: bot_meta.bot_avatar_seed,
                        bot_avatar_shape: bot_meta.bot_avatar_shape,
                        bot_avatar_color: bot_meta.bot_avatar_color,
                    });
                }
            }

            (music_tracks, music_albums, books, games)
        };

        let cached_shop = self.content_hub_state.shop_goods_cache.clone();
        cw.update(cx, |w, wcx| {
            w.sync_moments_music_snapshot(music_tracks, music_albums, wcx);
            w.sync_moments_books_snapshot(books, wcx);
            w.sync_moments_games_snapshot(games, wcx);
            if w.state.moments.viewer_user_id != viewer_uid {
                w.state.moments.viewer_user_id = viewer_uid;
                w.sync_moments_shop_goods(cached_shop, viewer_uid, None, wcx);
            } else if w.state.moments.shop_goods.is_empty() && !cached_shop.is_empty() {
                w.sync_moments_shop_goods(cached_shop, viewer_uid, None, wcx);
            }
        });
        self.sync_moments_active_media_status(cx);
        if self.scenes_workspace.is_some() {
            self.push_moments_items_to_scenes_workspace(cx);
        }
    }

    /// Fetches the WeChat-Shop-style goods list via `ShopClient` and hydrates Moments `商品`.
    pub fn refresh_moments_shop_goods(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let req_gen = self.content_hub_state.bump_shop_goods_gen();
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let viewer_uid = self.session_sync.user_id.map(|u| u as i64);
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| w.set_moments_shop_loading(true, wcx));
        }
        let query = ShopGoodsListQuery::default();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence.client.shop().list_goods(&fence.token, &query).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.content_hub_state.shop_goods_request_gen != req_gen
                {
                    return;
                }
                match res {
                    Ok(resp) => {
                        shell.content_hub_state.shop_goods_cache = resp.goods.clone();
                        if let Some(cw) = shell.community_workspace.clone() {
                            cw.update(cx, |w, wcx| {
                                w.sync_moments_shop_goods(resp.goods, viewer_uid, None, wcx);
                            });
                        }
                    }
                    Err(err) => {
                        let fallback = shell.content_hub_state.shop_goods_cache.clone();
                        if let Some(cw) = shell.community_workspace.clone() {
                            cw.update(cx, |w, wcx| {
                                w.sync_moments_shop_goods(
                                    fallback,
                                    viewer_uid,
                                    Some(err.to_string()),
                                    wcx,
                                );
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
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
        if self.active_panel == ActiveWorkspacePanel::Community
            || self.is_side_panel_feed_visible(cx)
        {
            self.hydrate_moments_verticals_if_needed(cx);
        } else {
            self.sync_moments_vertical_snapshots(cx);
        }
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
        let parsed_payload = serde_json::from_str::<serde_json::Value>(&payload_json).ok();

        if trimmed_kind.eq_ignore_ascii_case("creation_changed") {
            let cached = self.client.load_cached_my_creations(None, None);
            if !cached.is_empty() {
                self.content_hub.update(cx, |h, hcx| {
                    h.set_my_creations(cached);
                    hcx.notify();
                });
            }
            self.sync_apple_sidebar_badges(cx);
            self.sync_moments_vertical_snapshots(cx);
            self.refresh_my_creations(cx);
            let kind_str = parsed_payload
                .as_ref()
                .and_then(|v| v.get("kind"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if kind_str.eq_ignore_ascii_case("music") {
                self.refresh_content_hub_catalog(ContentHubSection::Music, cx);
            } else if kind_str.eq_ignore_ascii_case("book") {
                self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
            } else if kind_str.eq_ignore_ascii_case("game") {
                self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
            }
            cx.notify();
            return;
        }
        if trimmed_kind.eq_ignore_ascii_case("shop_goods_changed") {
            self.refresh_moments_shop_goods(cx);
            cx.notify();
            return;
        }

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
                if !self.require_auth_or_prompt_login(
                    "登录后即可发起私聊对话",
                    "Sign in to start a direct message",
                    cx,
                ) {
                    return;
                }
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
                if !self.require_auth_or_prompt_login(
                    "登录后即可分享动态到会话",
                    "Sign in to share posts to chat",
                    cx,
                ) {
                    return;
                }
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
                if !self.require_auth_or_prompt_login(
                    "登录后即可在对话中讨论动态",
                    "Sign in to discuss posts in chat",
                    cx,
                ) {
                    return;
                }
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
                if !self.require_auth_or_prompt_login(
                    "登录后即可发送任务到云端助手",
                    "Sign in to start this action with your assistant",
                    cx,
                ) {
                    return;
                }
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
                chat_id: _,
                bot_name,
            } => {
                self.run_living_moments_organize_pass(Some((bot_user_id, bot_name)), cx);
                cx.notify();
            }
            CommunityWorkspaceAction::OrganizeLivingMomentsNow => {
                self.run_living_moments_organize_pass(None, cx);
                cx.notify();
            }
            CommunityWorkspaceAction::PlayMomentsMusic {
                creation_id,
                track_id,
                open_full_view,
            } => {
                let target_mode = if open_full_view
                    || (self
                        .overlays
                        .floating_dock
                        .is_same_active_session(GlobalFloatingMediaKind::Music, &creation_id)
                        && track_id.as_deref().is_none_or(|tid| {
                            self.overlays.floating_dock.active_track_id.as_deref() == Some(tid)
                        }))
                {
                    GlobalFloatingDockMode::FullView
                } else {
                    GlobalFloatingDockMode::EdgeButton
                };

                let found = {
                    let h = self.content_hub.read(cx);
                    h.find_my_creation(&creation_id).cloned().or_else(|| {
                        h.find_catalog_item(&creation_id)
                            .map(catalog_item_to_temp_creation)
                    })
                };
                if let Some(creation) = found {
                    let track_idx = match (&creation.payload, track_id.as_deref()) {
                        (CreationPayload::Music(mp), Some(tid)) => mp
                            .tracks
                            .iter()
                            .position(|t| t.track_id == tid)
                            .unwrap_or(0),
                        _ => 0,
                    };
                    self.play_music_creation_with_mode(creation, track_idx, false, target_mode, cx);
                } else {
                    self.content_hub.update(cx, |h, hcx| {
                        h.selected_creation_id = Some(creation_id.clone());
                        h.active_action_hint = Some("play".to_string());
                        hcx.notify();
                    });
                    self.fetch_creation_detail_fenced(creation_id, cx);
                }
            }
            CommunityWorkspaceAction::PlayMomentsMusicAlbum { creation_id } => {
                let found = {
                    let h = self.content_hub.read(cx);
                    h.find_my_creation(&creation_id).cloned().or_else(|| {
                        h.find_catalog_item(&creation_id)
                            .map(catalog_item_to_temp_creation)
                    })
                };
                if let Some(creation) = found {
                    self.play_music_creation_with_mode(
                        creation,
                        0,
                        false,
                        GlobalFloatingDockMode::EdgeButton,
                        cx,
                    );
                } else {
                    self.content_hub.update(cx, |h, hcx| {
                        h.selected_creation_id = Some(creation_id.clone());
                        h.active_action_hint = Some("play".to_string());
                        hcx.notify();
                    });
                    self.fetch_creation_detail_fenced(creation_id, cx);
                }
            }
            CommunityWorkspaceAction::PublishMomentsMusic {
                title,
                artist,
                album_title,
                genre,
                lyrics_or_style,
                visibility,
                creator_bot_user_id,
                creator_chat_id,
            } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可发布音乐作品",
                    "Sign in to publish music",
                    cx,
                ) {
                    return;
                }
                let lang_owned = lang.to_string();
                let is_zh = lang_owned.starts_with("zh");
                let is_private = visibility == CreationVisibility::Private;
                let author_name = if !artist.trim().is_empty() {
                    artist.trim().to_string()
                } else {
                    self.session_sync
                        .username
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| tr_str(&lang_owned, "我", "Me").to_string())
                };
                let req = build_moments_music_creation_request(
                    &title,
                    &author_name,
                    &album_title,
                    &genre,
                    &lyrics_or_style,
                    visibility,
                    creator_bot_user_id,
                    creator_chat_id,
                    &lang_owned,
                );
                let Some(fence) = self.capture_client_fence() else {
                    if let Some(cw) = self.community_workspace.clone() {
                        cw.update(cx, |w, wcx| {
                            w.finish_moments_music_publish(
                                Some(
                                    tr_str(&lang_owned, "请先登录后发表音乐", "Sign in first")
                                        .to_string(),
                                ),
                                wcx,
                            );
                        });
                    }
                    return;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let created_res = fence.client.create_creation(&req).await;
                    let final_res: Result<(UserCreationDto, Option<String>), String> = match created_res {
                        Ok(created) if is_private => Ok((created, None)),
                        Ok(created) => {
                            match fence
                                .client
                                .submit_creation_for_review(&created.creation_id, None)
                                .await
                            {
                                Ok(resp) => {
                                    if resp.creation.review_status == CreationReviewStatus::Rejected
                                    {
                                        let reason = resp
                                            .moderation_verdict
                                            .as_ref()
                                            .map(|v| {
                                                let sum = if is_zh {
                                                    v.summary_zh.trim()
                                                } else {
                                                    v.summary_en.trim()
                                                };
                                                if v.remediation_hints.is_empty() {
                                                    sum.to_string()
                                                } else {
                                                    format!(
                                                        "{sum} ({})",
                                                        v.remediation_hints.join("；")
                                                    )
                                                }
                                            })
                                            .or_else(|| resp.creation.rejection_reason.clone())
                                            .unwrap_or_else(|| {
                                                tr_str(
                                                    &lang_owned,
                                                    "AI 审核未通过，请修改内容后重试",
                                                    "AI moderation rejected this submission; please revise and retry",
                                                )
                                                .to_string()
                                            });
                                        Err(reason)
                                    } else {
                                        let model_note = resp
                                            .moderation_verdict
                                            .as_ref()
                                            .map(|v| v.model_id.clone());
                                        Ok((resp.creation, model_note))
                                    }
                                }
                                Err(e) => Err(
                                    crate::views::content_hub::content_report_modal::format_moderation_error_for_ui(
                                        &e.to_string(),
                                        is_zh,
                                    ),
                                ),
                            }
                        }
                        Err(e) => Err(
                            crate::views::content_hub::content_report_modal::format_moderation_error_for_ui(
                                &e.to_string(),
                                is_zh,
                            ),
                        ),
                    };
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match final_res {
                            Ok((dto, _model_note)) => {
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.upsert_my_creation(dto);
                                    hcx.notify();
                                });
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.finish_moments_music_publish(None, wcx);
                                    });
                                }
                                shell.sync_moments_vertical_snapshots(cx);
                                shell.refresh_my_creations(cx);
                                shell.refresh_content_hub_catalog(ContentHubSection::Music, cx);
                                shell.show_non_chat_toast(
                                    if is_private {
                                        tr_str(
                                            &lang_owned,
                                            "已私密发布（仅自己可见，免审核）",
                                            "Published privately (only visible to you, no review)",
                                        )
                                    } else {
                                        tr_str(
                                            &lang_owned,
                                            "官方订阅模型 AI 审核通过 · 音乐已自动上架",
                                            "Approved by Official AI Reviewer · Music auto-published",
                                        )
                                    },
                                    2800,
                                    cx,
                                );
                            }
                            Err(err) => {
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.finish_moments_music_publish(Some(err.clone()), wcx);
                                    });
                                }
                                shell.refresh_my_creations(cx);
                                shell.sync_moments_vertical_snapshots(cx);
                                shell.show_non_chat_toast(err, 4000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            CommunityWorkspaceAction::RefreshMomentsMusic => {
                self.refresh_my_creations(cx);
                self.refresh_content_hub_catalog(ContentHubSection::Music, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            CommunityWorkspaceAction::OpenMomentsBook {
                creation_id,
                open_full_view,
            } => {
                let target_mode = if open_full_view
                    || self
                        .overlays
                        .floating_dock
                        .is_same_active_session(GlobalFloatingMediaKind::Book, &creation_id)
                {
                    GlobalFloatingDockMode::FullView
                } else {
                    GlobalFloatingDockMode::EdgeButton
                };
                let found = {
                    let h = self.content_hub.read(cx);
                    h.find_my_creation(&creation_id).cloned().or_else(|| {
                        h.find_catalog_item(&creation_id)
                            .map(catalog_item_to_temp_creation)
                    })
                };
                if let Some(creation) = found {
                    let opened = self.activate_floating_book_session(&creation, target_mode, cx);
                    if !opened {
                        self.content_hub.update(cx, |h, hcx| {
                            h.selected_creation_id = Some(creation_id.clone());
                            h.active_action_hint = Some("read".to_string());
                            hcx.notify();
                        });
                        self.fetch_creation_detail_fenced(creation_id, cx);
                    }
                } else {
                    self.content_hub.update(cx, |h, hcx| {
                        h.selected_creation_id = Some(creation_id.clone());
                        h.active_action_hint = Some("read".to_string());
                        hcx.notify();
                    });
                    self.fetch_creation_detail_fenced(creation_id, cx);
                }
            }
            CommunityWorkspaceAction::PublishMomentsBook {
                title,
                author,
                summary,
                chapter_title,
                chapter_content,
                visibility,
                creator_bot_user_id,
                creator_chat_id,
            } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可发布图书作品",
                    "Sign in to publish books",
                    cx,
                ) {
                    return;
                }
                let lang_owned = lang.to_string();
                let is_zh = lang_owned.starts_with("zh");
                let is_private = visibility == CreationVisibility::Private;
                let author_name = if !author.trim().is_empty() {
                    author.trim().to_string()
                } else {
                    self.session_sync
                        .username
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| tr_str(&lang_owned, "我", "Me").to_string())
                };
                let req = build_moments_book_creation_request(
                    &title,
                    &author_name,
                    &summary,
                    &chapter_title,
                    &chapter_content,
                    visibility,
                    creator_bot_user_id,
                    creator_chat_id,
                    &lang_owned,
                );
                let Some(fence) = self.capture_client_fence() else {
                    if let Some(cw) = self.community_workspace.clone() {
                        cw.update(cx, |w, wcx| {
                            w.finish_moments_book_publish(
                                Some(
                                    tr_str(&lang_owned, "请先登录后发表图书", "Sign in first")
                                        .to_string(),
                                ),
                                wcx,
                            );
                        });
                    }
                    return;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let created_res = fence.client.create_creation(&req).await;
                    let final_res: Result<UserCreationDto, String> = match created_res {
                        Ok(created) if is_private => Ok(created),
                        Ok(created) => {
                            match fence
                                .client
                                .submit_creation_for_review(&created.creation_id, None)
                                .await
                            {
                                Ok(resp) => {
                                    if resp.creation.review_status == CreationReviewStatus::Rejected
                                    {
                                        let reason = resp
                                            .moderation_verdict
                                            .as_ref()
                                            .map(|v| {
                                                let sum = if is_zh {
                                                    v.summary_zh.trim()
                                                } else {
                                                    v.summary_en.trim()
                                                };
                                                if v.remediation_hints.is_empty() {
                                                    sum.to_string()
                                                } else {
                                                    format!(
                                                        "{sum} ({})",
                                                        v.remediation_hints.join("；")
                                                    )
                                                }
                                            })
                                            .or_else(|| resp.creation.rejection_reason.clone())
                                            .unwrap_or_else(|| {
                                                tr_str(
                                                    &lang_owned,
                                                    "AI 审核未通过，请按建议修改后重新提交",
                                                    "AI moderation rejected this book; please revise and retry",
                                                )
                                                .to_string()
                                            });
                                        Err(reason)
                                    } else {
                                        Ok(resp.creation)
                                    }
                                }
                                Err(e) => Err(
                                    crate::views::content_hub::content_report_modal::format_moderation_error_for_ui(
                                        &e.to_string(),
                                        is_zh,
                                    ),
                                ),
                            }
                        }
                        Err(e) => Err(
                            crate::views::content_hub::content_report_modal::format_moderation_error_for_ui(
                                &e.to_string(),
                                is_zh,
                            ),
                        ),
                    };
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match final_res {
                            Ok(dto) => {
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.upsert_my_creation(dto);
                                    hcx.notify();
                                });
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.finish_moments_book_publish(None, wcx);
                                    });
                                }
                                shell.sync_moments_vertical_snapshots(cx);
                                shell.refresh_my_creations(cx);
                                shell.refresh_content_hub_catalog(ContentHubSection::Books, cx);
                                shell.show_non_chat_toast(
                                    if is_private {
                                        tr_str(
                                            &lang_owned,
                                            "已私密发布（仅自己可见，免审核）",
                                            "Published privately (only visible to you, no review)",
                                        )
                                    } else {
                                        tr_str(
                                            &lang_owned,
                                            "官方订阅模型 AI 审核通过 · 图书已自动上架",
                                            "Approved by Official AI Reviewer · Book auto-published",
                                        )
                                    },
                                    2800,
                                    cx,
                                );
                            }
                            Err(err) => {
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.finish_moments_book_publish(Some(err.clone()), wcx);
                                    });
                                }
                                shell.refresh_my_creations(cx);
                                shell.sync_moments_vertical_snapshots(cx);
                                shell.show_non_chat_toast(err, 4000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            CommunityWorkspaceAction::RefreshMomentsBooks => {
                self.refresh_my_creations(cx);
                self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            CommunityWorkspaceAction::LaunchMomentsGame {
                game_id,
                title,
                source,
                app_id,
                creation_id,
                launch_url,
                local_path: _,
                open_full_view,
            } => {
                let target_mode = if open_full_view
                    || self
                        .overlays
                        .floating_dock
                        .is_same_active_session(GlobalFloatingMediaKind::Game, &game_id)
                {
                    GlobalFloatingDockMode::FullView
                } else {
                    GlobalFloatingDockMode::EdgeButton
                };

                let (subtitle, target) = match source {
                    MomentsGameSource::InstalledMiniApp => {
                        let resolved_id = app_id.unwrap_or_else(|| game_id.clone());
                        (
                            tr_str(lang, "小程序 · 游戏", "MiniApp · Game").to_string(),
                            FloatingGameTarget::InstalledFapp {
                                app_id: resolved_id,
                                version: None,
                            },
                        )
                    }
                    MomentsGameSource::HostedMiniApp => {
                        if let Some((bot_un, short_n)) = game_id.split_once('/') {
                            (
                                format!("@{bot_un}"),
                                FloatingGameTarget::OnlineMiniApp {
                                    bot_username: bot_un.to_string(),
                                    short_name: short_n.to_string(),
                                    web_url: launch_url,
                                },
                            )
                        } else {
                            let resolved_id = app_id.unwrap_or_else(|| game_id.clone());
                            (
                                tr_str(lang, "网页游戏小程序", "Hosted Game MiniApp").to_string(),
                                FloatingGameTarget::HostedUrl {
                                    app_id: resolved_id,
                                    launch_url: launch_url.unwrap_or_default(),
                                },
                            )
                        }
                    }
                    MomentsGameSource::StoreMiniApp => {
                        let resolved_id = app_id.unwrap_or_else(|| game_id.clone());
                        let catalog_match = self
                            .content_hub
                            .read(cx)
                            .available_fapp_catalog()
                            .into_iter()
                            .find(|it| it.id == resolved_id);
                        let (version, is_hosted, resolved_url) = if let Some(it) = catalog_match {
                            let is_h = it.distribution_kind == AppDistributionKind::HostedUrl;
                            let url = it
                                .hosted_web
                                .as_ref()
                                .map(|hw| hw.launch_url.clone())
                                .or(launch_url);
                            (it.version, is_h, url)
                        } else {
                            (String::new(), launch_url.is_some(), launch_url)
                        };
                        (
                            tr_str(lang, "应用商店 · 游戏", "Store · Game").to_string(),
                            FloatingGameTarget::RemoteStoreApp {
                                app_id: resolved_id,
                                version,
                                is_hosted_url: is_hosted,
                                launch_url: resolved_url,
                            },
                        )
                    }
                    MomentsGameSource::LegacyCatalogGame => {
                        let cid = creation_id.unwrap_or_else(|| game_id.clone());
                        if target_mode == GlobalFloatingDockMode::EdgeButton {
                            let found = {
                                let h = self.content_hub.read(cx);
                                h.find_my_creation(&cid).cloned().or_else(|| {
                                    h.find_catalog_item(&cid).map(catalog_item_to_temp_creation)
                                })
                            };
                            if let Some(c) = found {
                                let seed =
                                    (chrono::Utc::now().timestamp_millis() as u64).wrapping_add(1337);
                                self.content_hub.update(cx, |h, hcx| {
                                    let _ = h.launch_game_for_creation(&c, seed);
                                    hcx.notify();
                                });
                            }
                        }
                        (
                            tr_str(lang, "互动小游戏", "Interactive Game").to_string(),
                            FloatingGameTarget::LegacyCreation { creation_id: cid },
                        )
                    }
                };

                self.activate_floating_game_session(
                    game_id,
                    title,
                    subtitle,
                    "🎮".to_string(),
                    "#6366F1".to_string(),
                    "#111827".to_string(),
                    "#818CF8".to_string(),
                    None,
                    target,
                    target_mode,
                    cx,
                );
            }
            CommunityWorkspaceAction::CreateGameMiniApp => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可创建与发布小游戏",
                    "Sign in to create and publish Mini App games",
                    cx,
                ) {
                    return;
                }
                self.miniapp_studio_open_game_creation_flow(cx);
            }
            CommunityWorkspaceAction::OpenMiniAppStoreGames => {
                self.open_marketplace_tab(MarketplaceNavTab::MiniApps, cx);
                self.content_hub.update(cx, |h, hcx| {
                    h.selected_genre_filter = Some("game".to_string());
                    h.selected_creation_id = None;
                    h.selected_catalog_item = None;
                    h.selected_detail_creation = None;
                    hcx.notify();
                });
                cx.notify();
            }
            CommunityWorkspaceAction::RefreshMomentsGames => {
                self.sync_fapp_contributions(cx);
                self.sync_local_miniapps_to_content_hub(cx);
                self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            CommunityWorkspaceAction::CreateShopGoods { request } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可上架与管理商品",
                    "Sign in to list and manage shop items",
                    cx,
                ) {
                    return;
                }
                let lang_owned = lang.to_string();
                let viewer_uid = self.session_sync.user_id.unwrap_or(0) as i64;
                let default_seller = self
                    .session_sync
                    .username
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| tr_str(&lang_owned, "我", "Me").to_string());
                let Some(fence) = self.capture_client_fence() else {
                    let local = build_local_fallback_shop_goods(&request, viewer_uid, &default_seller);
                    self.content_hub_state.shop_goods_cache.insert(0, local.clone());
                    if let Some(cw) = self.community_workspace.clone() {
                        cw.update(cx, |w, wcx| {
                            w.upsert_moments_shop_goods_item(local, wcx);
                            w.finish_moments_shop_mutation(None, wcx);
                        });
                    }
                    cx.notify();
                    return;
                };
                let req_clone = request.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .shop()
                        .create_goods(&fence.token, &req_clone)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(resp) => {
                                upsert_shop_goods_cache(
                                    &mut shell.content_hub_state.shop_goods_cache,
                                    resp.goods.clone(),
                                );
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.upsert_moments_shop_goods_item(resp.goods, wcx);
                                        w.finish_moments_shop_mutation(None, wcx);
                                    });
                                }
                                shell.show_non_chat_toast(
                                    tr_str(&lang_owned, "商品已上架", "Product listed"),
                                    2200,
                                    cx,
                                );
                            }
                            Err(err) => {
                                // Offline/network graceful fallback so local authoring stays responsive.
                                let local = build_local_fallback_shop_goods(
                                    &req_clone,
                                    viewer_uid,
                                    &default_seller,
                                );
                                upsert_shop_goods_cache(
                                    &mut shell.content_hub_state.shop_goods_cache,
                                    local.clone(),
                                );
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.upsert_moments_shop_goods_item(local, wcx);
                                        w.finish_moments_shop_mutation(None, wcx);
                                    });
                                }
                                shell.show_non_chat_toast(
                                    format!(
                                        "{} ({})",
                                        tr_str(&lang_owned, "已本地暂存商品", "Saved locally"),
                                        err
                                    ),
                                    3000,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            CommunityWorkspaceAction::UpdateShopGoods { goods_id, request } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可编辑商品信息",
                    "Sign in to edit shop items",
                    cx,
                ) {
                    return;
                }
                let lang_owned = lang.to_string();
                if goods_id.starts_with("local_goods_") {
                    if let Some(existing) = self
                        .content_hub_state
                        .shop_goods_cache
                        .iter_mut()
                        .find(|g| g.id == goods_id)
                    {
                        apply_shop_goods_patch_local(existing, &request);
                        let updated = existing.clone();
                        if let Some(cw) = self.community_workspace.clone() {
                            cw.update(cx, |w, wcx| {
                                w.upsert_moments_shop_goods_item(updated, wcx);
                                w.finish_moments_shop_mutation(None, wcx);
                            });
                        }
                    }
                    cx.notify();
                    return;
                }
                let Some(fence) = self.capture_client_fence() else {
                    if let Some(cw) = self.community_workspace.clone() {
                        cw.update(cx, |w, wcx| {
                            w.finish_moments_shop_mutation(
                                Some(tr_str(&lang_owned, "请先登录", "Sign in first").to_string()),
                                wcx,
                            );
                        });
                    }
                    return;
                };
                let req_clone = request.clone();
                let gid_clone = goods_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .shop()
                        .update_goods(&fence.token, &gid_clone, &req_clone)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(resp) => {
                                upsert_shop_goods_cache(
                                    &mut shell.content_hub_state.shop_goods_cache,
                                    resp.goods.clone(),
                                );
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.upsert_moments_shop_goods_item(resp.goods, wcx);
                                        w.finish_moments_shop_mutation(None, wcx);
                                    });
                                }
                                shell.show_non_chat_toast(
                                    tr_str(&lang_owned, "商品已更新", "Product updated"),
                                    2200,
                                    cx,
                                );
                            }
                            Err(err) => {
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.finish_moments_shop_mutation(Some(err.to_string()), wcx);
                                    });
                                }
                                shell.show_non_chat_toast(err.to_string(), 3000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            CommunityWorkspaceAction::DeleteShopGoods { goods_id } => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可下架或删除商品",
                    "Sign in to remove shop items",
                    cx,
                ) {
                    return;
                }
                let lang_owned = lang.to_string();
                let removed_backup = self
                    .content_hub_state
                    .shop_goods_cache
                    .iter()
                    .find(|g| g.id == goods_id)
                    .cloned();
                self.content_hub_state
                    .shop_goods_cache
                    .retain(|g| g.id != goods_id);
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| {
                        w.remove_moments_shop_goods_item(&goods_id, wcx);
                    });
                }
                if goods_id.starts_with("local_goods_") {
                    cx.notify();
                    return;
                }
                let Some(fence) = self.capture_client_fence() else {
                    cx.notify();
                    return;
                };
                let gid_clone = goods_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .shop()
                        .delete_goods(&fence.token, &gid_clone)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(_) => {
                                shell.show_non_chat_toast(
                                    tr_str(&lang_owned, "商品已删除", "Product deleted"),
                                    2200,
                                    cx,
                                );
                            }
                            Err(err) => {
                                if let Some(backup) = removed_backup {
                                    upsert_shop_goods_cache(
                                        &mut shell.content_hub_state.shop_goods_cache,
                                        backup.clone(),
                                    );
                                    if let Some(cw) = shell.community_workspace.clone() {
                                        cw.update(cx, |w, wcx| {
                                            w.upsert_moments_shop_goods_item(backup, wcx);
                                        });
                                    }
                                }
                                shell.show_non_chat_toast(err.to_string(), 3000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            CommunityWorkspaceAction::RefreshShopGoods => {
                self.refresh_moments_shop_goods(cx);
            }
            CommunityWorkspaceAction::OpenImmersiveBrowse {
                filter,
                focus_item_id,
            } => {
                self.open_moments_immersive_browse(filter, focus_item_id, cx);
            }
            CommunityWorkspaceAction::OpenPublishCodeScene { actor_id } => {
                self.open_publish_code_scene_from_moments(actor_id, cx);
            }
            CommunityWorkspaceAction::RefreshCodeScenes => {
                self.refresh_moments_code_scenes(cx);
            }
            CommunityWorkspaceAction::OpenContentReportModal {
                domain,
                target_id,
                target_title,
            } => {
                self.open_content_report_modal(domain, target_id, target_title, cx);
            }
            CommunityWorkspaceAction::RequestLogin { zh_title, en_title } => {
                let _ = self.require_auth_or_prompt_login(&zh_title, &en_title, cx);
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
                self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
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
                self.open_marketplace_tab(MarketplaceNavTab::Plugins, cx);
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

    /// Converts live Moments vertical snapshots (Games, Books, Moments posts) and the live
    /// Human + Bot identity catalog into the polymorphic Douyin immersive browse payloads.
    fn build_immersive_moments_payloads(
        &self,
        cx: &App,
    ) -> (
        Vec<ImmersiveFeedItem>,
        Vec<ImmersiveAuthorInfo>,
        Vec<ImmersiveAuthorInfo>,
        Option<String>,
    ) {
        let lang = self.active_lang_id();
        let is_zh = lang.starts_with("zh");
        let (human, identities) = self.build_moments_identity_catalog(cx);

        let to_author_info = |opt: &MomentsIdentityOption| ImmersiveAuthorInfo {
            actor_id: opt.actor_id.clone(),
            is_bot: opt.is_bot(),
            bot_id: opt.bot_id,
            display_name: opt.display_name.clone(),
            handle: opt.display_handle(),
            avatar_seed: opt.avatar_seed.clone(),
            avatar_shape: opt.avatar_shape.clone(),
            avatar_color: opt
                .avatar_color
                .clone()
                .unwrap_or_else(|| "#6366F1".to_string()),
            avatar_url: opt.avatar_url.clone(),
        };

        let publish_identities: Vec<ImmersiveAuthorInfo> =
            identities.iter().map(&to_author_info).collect();
        let bot_resolver_entries: Vec<ImmersiveAuthorInfo> = identities
            .iter()
            .filter(|id| id.is_bot())
            .map(&to_author_info)
            .collect();

        let mut external_items: Vec<ImmersiveFeedItem> = Vec::new();
        let Some(ref cw) = self.community_workspace else {
            return (
                external_items,
                publish_identities,
                bot_resolver_entries,
                Some(human.actor_id),
            );
        };

        let r = cw.read(cx);
        let moments = &r.state.moments;
        let active_identity = moments.active_identity(is_zh);
        let active_aid = active_identity.actor_id.clone();
        let media_base = if !r.media_base_url.trim().is_empty() {
            r.media_base_url.trim().trim_end_matches('/').to_string()
        } else {
            self.client
                .http_client
                .base_url
                .trim_end_matches('/')
                .to_string()
        };
        let resolve_media_ref = |local_path: Option<&str>, url: Option<&str>| -> Option<String> {
            if let Some(lp) = local_path.map(str::trim).filter(|s| !s.is_empty()) {
                if Path::new(lp).is_file() {
                    return Some(lp.to_string());
                }
            }
            if let Some(raw) = url.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(fid) =
                    crate::views::community::moments_sync::extract_moment_media_file_id(raw)
                {
                    if let Some(cached) =
                        crate::views::stage::rich_meta::lookup_local_media_path(&fid)
                    {
                        return Some(cached.to_string_lossy().to_string());
                    }
                    return Some(raw.to_string());
                }
                let lower = raw.to_ascii_lowercase();
                if lower.starts_with("data:image/")
                    || lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("file://")
                    || Path::new(raw).is_file()
                {
                    return Some(raw.to_string());
                }
                if raw.starts_with('/') && !media_base.is_empty() {
                    return Some(format!("{media_base}{raw}"));
                }
                return Some(raw.to_string());
            }
            local_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };

        // 1. Games (`MomentsGameItem`)
        for (idx, g) in moments.games.iter().enumerate() {
            let author = if let Some(bid) = g.bot_id.filter(|&id| id > 0) {
                let dname = g
                    .bot_display_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| g.bot_username.clone())
                    .unwrap_or_else(|| g.developer.clone());
                let handle = g
                    .bot_username
                    .as_deref()
                    .and_then(clean_moment_handle)
                    .map(|u| format!("@{u}"))
                    .unwrap_or_else(|| format!("@bot_{bid}"));
                ImmersiveAuthorInfo {
                    actor_id: format!("bot:{bid}"),
                    is_bot: true,
                    bot_id: Some(bid),
                    display_name: dname,
                    handle,
                    avatar_seed: g
                        .bot_avatar_seed
                        .clone()
                        .unwrap_or_else(|| format!("bot-{bid}")),
                    avatar_shape: g.bot_avatar_shape.clone(),
                    avatar_color: g
                        .bot_avatar_color
                        .clone()
                        .unwrap_or_else(|| "#6366F1".to_string()),
                    avatar_url: resolve_media_ref(None, g.bot_avatar_url.as_deref()),
                }
            } else {
                let dev = if g.developer.trim().is_empty() {
                    tr_str(lang, "小程序游戏", "Game MiniApp").to_string()
                } else {
                    g.developer.clone()
                };
                ImmersiveAuthorInfo {
                    actor_id: format!("game_dev:{}", g.id),
                    is_bot: false,
                    bot_id: None,
                    display_name: dev.clone(),
                    handle: format!("@{}", dev.trim().trim_start_matches('@')),
                    avatar_seed: g.id.clone(),
                    avatar_shape: None,
                    avatar_color: format!("#{:06X}", g.accent_hex & 0xFF_FFFF),
                    avatar_url: resolve_media_ref(None, g.icon_url.as_deref()),
                }
            };
            external_items.push(ImmersiveFeedItem {
                id: format!("game:{}", g.id),
                title: g.title.clone(),
                description: g.description.clone(),
                tags: vec![g.category.clone()],
                author,
                likes_count: g.play_count,
                comments_count: 0,
                bookmarks_count: 0,
                is_liked: false,
                is_bookmarked: g.is_installed,
                created_at: 1_000_000 - (idx as i64),
                payload: ImmersiveItemPayload::Game {
                    id: g.id.clone(),
                    launch_url: g.launch_url.clone(),
                    app_id: g.app_id.clone(),
                    package_id: g.app_id.clone(),
                    subtitle: if g.developer.trim().is_empty() {
                        g.category.clone()
                    } else {
                        g.developer.clone()
                    },
                    cover_url: resolve_media_ref(None, g.icon_url.as_deref()),
                    rating_text: None,
                    install_count: g.play_count,
                    is_installed: g.is_installed,
                },
            });
        }

        // 2. Books (`MomentsBookItem`)
        for (idx, b) in moments.books.iter().enumerate() {
            let author = if let Some(bid) = b.bot_id.filter(|&id| id > 0) {
                let dname = b
                    .bot_display_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| b.bot_username.clone())
                    .unwrap_or_else(|| b.author.clone());
                let handle = b
                    .bot_username
                    .as_deref()
                    .and_then(clean_moment_handle)
                    .map(|u| format!("@{u}"))
                    .unwrap_or_else(|| format!("@bot_{bid}"));
                ImmersiveAuthorInfo {
                    actor_id: format!("bot:{bid}"),
                    is_bot: true,
                    bot_id: Some(bid),
                    display_name: dname,
                    handle,
                    avatar_seed: b
                        .bot_avatar_seed
                        .clone()
                        .unwrap_or_else(|| format!("bot-{bid}")),
                    avatar_shape: b.bot_avatar_shape.clone(),
                    avatar_color: b
                        .bot_avatar_color
                        .clone()
                        .unwrap_or_else(|| "#D97706".to_string()),
                    avatar_url: resolve_media_ref(None, b.bot_avatar_url.as_deref()),
                }
            } else {
                let name = if b.author.trim().is_empty() {
                    b.creator_name.clone()
                } else {
                    b.author.clone()
                };
                ImmersiveAuthorInfo {
                    actor_id: format!("book_author:{}", b.creation_id),
                    is_bot: false,
                    bot_id: None,
                    display_name: name.clone(),
                    handle: format!("@{}", name.trim().trim_start_matches('@')),
                    avatar_seed: b.creation_id.clone(),
                    avatar_shape: None,
                    avatar_color: format!("#{:06X}", b.cover_accent_hex & 0xFF_FFFF),
                    avatar_url: None,
                }
            };
            let ch_subtitle = if is_zh {
                format!("{} · {} 章", b.author, b.chapter_count.max(1))
            } else {
                format!("{} · {} ch", b.author, b.chapter_count.max(1))
            };
            external_items.push(ImmersiveFeedItem {
                id: format!("book:{}", b.creation_id),
                title: b.title.clone(),
                description: b.summary.clone(),
                tags: vec![if is_zh {
                    "图书".to_string()
                } else {
                    "Book".to_string()
                }],
                author,
                likes_count: b.read_count,
                comments_count: 0,
                bookmarks_count: if b.favorited { 1 } else { 0 },
                is_liked: b.favorited,
                is_bookmarked: b.favorited,
                created_at: 900_000 - (idx as i64),
                payload: ImmersiveItemPayload::Book {
                    id: b.creation_id.clone(),
                    creation_id: b.creation_id.clone(),
                    subtitle: ch_subtitle,
                    excerpt: b.summary.clone(),
                    cover_url: resolve_media_ref(None, b.cover_image_url.as_deref()),
                    chapter_count: b.chapter_count.min(u32::MAX as usize) as u32,
                    read_progress_pct: b.progress_percent,
                    is_favorited: b.favorited,
                },
            });
        }

        // 3. Moments Posts (`FeedPost`)
        for post in &moments.posts {
            if post.dismissed {
                continue;
            }
            let author_id = effective_post_author_id(post);
            let resolved = moments.resolve_actor(&author_id, is_zh);
            let is_bot = post.author_kind == FeedAuthorKind::Bot
                || post.author_bot_id.is_some()
                || resolved.is_bot();
            let bot_id = post.author_bot_id.or(resolved.bot_id);
            let display_name = if !post.author_name.trim().is_empty() {
                post.author_name.clone()
            } else {
                resolved.display_name.clone()
            };
            let handle = post
                .author_handle
                .as_deref()
                .and_then(clean_moment_handle)
                .map(|h| format!("@{h}"))
                .unwrap_or_else(|| resolved.display_handle());
            let author = ImmersiveAuthorInfo {
                actor_id: author_id.clone(),
                is_bot,
                bot_id,
                display_name,
                handle,
                avatar_seed: if !resolved.avatar_seed.trim().is_empty() {
                    resolved.avatar_seed.clone()
                } else if let Some(bid) = bot_id {
                    format!("bot-{bid}")
                } else {
                    author_id
                },
                avatar_shape: post
                    .author_avatar_shape
                    .clone()
                    .or_else(|| resolved.avatar_shape.clone()),
                avatar_color: post
                    .author_avatar_color
                    .clone()
                    .or_else(|| resolved.avatar_color.clone())
                    .unwrap_or_else(|| "#3B82F6".to_string()),
                avatar_url: resolve_media_ref(
                    None,
                    post.author_avatar_url
                        .as_deref()
                        .or(resolved.avatar_url.as_deref()),
                ),
            };
            let title = if !post.title.trim().is_empty() {
                post.title.trim().to_string()
            } else {
                post.body
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
                    .chars()
                    .take(64)
                    .collect()
            };
            let media_urls: Vec<String> = post
                .media
                .iter()
                .filter_map(|m| resolve_media_ref(m.local_path.as_deref(), m.url.as_deref()))
                .collect();
            let likes_count = post.likes.len().max(post.like_count as usize) as u64;
            let comments_count = post.comments.len().max(post.reply_count as usize) as u64;
            let is_liked = moments.is_post_liked_by(post, &active_aid);
            external_items.push(ImmersiveFeedItem {
                id: format!("moment:{}", post.id),
                title,
                description: post.body.clone(),
                tags: post.tags.clone(),
                author,
                likes_count,
                comments_count,
                bookmarks_count: if post.is_bookmarked { 1 } else { 0 },
                is_liked,
                is_bookmarked: post.is_bookmarked,
                created_at: post.created_at_ms,
                payload: ImmersiveItemPayload::MomentPost {
                    post_id: post.id.clone(),
                    media_urls,
                    tags: post.tags.clone(),
                },
            });
        }

        (
            external_items,
            publish_identities,
            bot_resolver_entries,
            Some(active_aid),
        )
    }

    /// Pushes live Moments items and unified UI plugins (installed `.fapp`, Plugin Market, and
    /// offline showcase catalog) into `ScenesWorkspace` so "刷一刷" always mirrors real data.
    pub fn push_moments_items_to_scenes_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(sw) = self.scenes_workspace.clone() else {
            return;
        };
        let ui_plugins = self.build_unified_swipe_ui_plugins(cx);
        let (external_items, publish_identities, bot_resolver_entries, active_actor_id) =
            self.build_immersive_moments_payloads(cx);
        sw.update(cx, |w, wcx| {
            w.set_bot_avatar_resolver_entries(bot_resolver_entries, wcx);
            w.set_available_publish_identities(publish_identities, active_actor_id, wcx);
            w.set_ui_plugins(ui_plugins, wcx);
            w.set_external_moments_items(external_items, wcx);
        });
    }

    /// Enters the full-screen "刷一刷" interactive UI plugin & 3D world swipe feed,
    /// highlighting the dedicated left-rail `刷一刷` (`AppleSidebarSection::Scenes`) destination.
    pub fn open_moments_immersive_browse(
        &mut self,
        filter: ImmersiveFeedFilter,
        focus_item_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let _ = filter;
        self.open_scenes_workspace_focused(focus_item_id, cx);
    }

    /// Opens the Bot-bound Publish Code Scene modal directly from Moments.
    pub fn open_publish_code_scene_from_moments(
        &mut self,
        actor_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.require_auth_or_prompt_login(
            "登录后即可发布代码场景",
            "Sign in to publish a Code Scene",
            cx,
        ) {
            return;
        }
        self.open_moments_immersive_browse(ImmersiveFeedFilter::CodeScenes, None, cx);
        let is_authed = self.is_authenticated;
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.set_authenticated(is_authed);
                if w.palette != pal {
                    w.set_palette(pal, wcx);
                }
                if w.language_id != lang {
                    w.set_language(lang, wcx);
                }
                w.open_publish_modal_for_actor(actor_id, wcx);
            });
        }
    }

    /// Triggers a real server refresh of Code Scenes and pushes results into `CommunityWorkspace`.
    pub fn refresh_moments_code_scenes(&mut self, cx: &mut Context<Self>) {
        let _ = self.ensure_scenes_workspace(cx);
        if let Some(cw) = self.community_workspace.clone() {
            let existing = cw.read(cx).state.moments.code_scenes.clone();
            cw.update(cx, |w, wcx| w.set_code_scenes(existing, true, wcx));
        }
        self.refresh_scenes_feed_from_server(CodeSceneFeedTab::ForYou, cx);
    }

    /// Exits the full-screen Douyin immersive browse surface cleanly back to Moments (`动态`),
    /// hiding any native WKWebView/CEF stage immediately.
    pub fn exit_immersive_browse_to_moments(&mut self, cx: &mut Context<Self>) {
        let current_scenes = self
            .scenes_workspace
            .as_ref()
            .map(|sw| sw.read(cx).current_code_scenes());
        self.leave_scenes_panel_if_active(cx);
        let cw = self.ensure_community_workspace_background(cx);
        if let Some(scenes) = current_scenes {
            cw.update(cx, |w, wcx| w.set_code_scenes(scenes, false, wcx));
        }
        self.active_panel = ActiveWorkspacePanel::Community;
        self.sync_nav_rail_destination_silent(NavDestination::Community, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Synchronizes real server-loaded Code Scenes from `ScenesWorkspace` into `CommunityWorkspace`
    /// so the Moments `代码场景` tab stays live without duplicate fetches.
    pub fn sync_scenes_to_community_workspace(
        &mut self,
        scenes: Vec<CodeSceneDto>,
        loading: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| w.set_code_scenes(scenes, loading, wcx));
        }
    }

    /// Opens a Bot/actor 1:1 chat (or Moments profile fallback) when tapping a right-rail avatar
    /// or `@BotName` inside the Douyin immersive feed.
    pub fn open_bot_or_actor_chat_from_immersive(
        &mut self,
        actor_id: String,
        bot_id: Option<i64>,
        _display_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.leave_scenes_panel_if_active(cx);
        let resolved_uid = bot_id.filter(|&id| id > 0).or_else(|| {
            actor_id
                .trim()
                .strip_prefix("bot:")
                .or_else(|| actor_id.trim().strip_prefix("user:"))
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&id| id > 0)
        });
        if let Some(uid) = resolved_uid {
            self.handle_community_action(
                CommunityWorkspaceAction::OpenDmWithActor {
                    linked_user_id: uid,
                },
                cx,
            );
        } else {
            let cw = self.open_community_workspace(cx);
            cw.update(cx, |w, wcx| {
                w.open_moment_profile_album(actor_id, wcx);
            });
        }
    }

    /// Opens a Book in full reader view from the Douyin immersive feed.
    pub fn open_book_from_immersive(&mut self, creation_id: String, cx: &mut Context<Self>) {
        self.handle_community_action(
            CommunityWorkspaceAction::OpenMomentsBook {
                creation_id,
                open_full_view: true,
            },
            cx,
        );
    }

    /// Launches a Game MiniApp or catalog game in full view from the Douyin immersive feed.
    pub fn launch_game_from_immersive(&mut self, game_id: String, cx: &mut Context<Self>) {
        let found = self.community_workspace.as_ref().and_then(|cw| {
            let moments = &cw.read(cx).state.moments;
            moments
                .games
                .iter()
                .find(|g| {
                    g.id == game_id
                        || g.app_id.as_deref() == Some(game_id.as_str())
                        || g.creation_id.as_deref() == Some(game_id.as_str())
                })
                .cloned()
        });
        if let Some(g) = found {
            self.handle_community_action(
                CommunityWorkspaceAction::LaunchMomentsGame {
                    game_id: g.id,
                    title: g.title,
                    source: g.source,
                    app_id: g.app_id,
                    creation_id: g.creation_id,
                    launch_url: g.launch_url,
                    local_path: g.local_path,
                    open_full_view: true,
                },
                cx,
            );
        } else {
            self.handle_community_action(
                CommunityWorkspaceAction::LaunchMomentsGame {
                    game_id: game_id.clone(),
                    title: game_id.clone(),
                    source: MomentsGameSource::InstalledMiniApp,
                    app_id: Some(game_id),
                    creation_id: None,
                    launch_url: None,
                    local_path: None,
                    open_full_view: true,
                },
                cx,
            );
        }
    }

    /// Toggles a real server-synced Moment like from the Douyin immersive feed and re-syncs items.
    pub fn toggle_moment_like_from_immersive(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| w.toggle_moment_like(post_id, wcx));
            self.push_moments_items_to_scenes_workspace(cx);
        }
    }

    /// Toggles a Moment bookmark from the Douyin immersive feed and re-syncs items.
    pub fn toggle_moment_bookmark_from_immersive(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| w.toggle_editorial_post_bookmark(post_id, wcx));
            self.push_moments_items_to_scenes_workspace(cx);
        }
    }

    /// Toggles Book favorite state from the Douyin immersive feed and persists to server.
    pub fn toggle_book_favorite_from_immersive(
        &mut self,
        creation_id: String,
        cx: &mut Context<Self>,
    ) {
        if !self.require_auth_or_prompt_login(
            "登录后即可收藏图书",
            "Sign in to bookmark books",
            cx,
        ) {
            return;
        }
        let next_fav = {
            let h = self.content_hub.read(cx);
            !h.my_creation_states
                .get(&creation_id)
                .is_some_and(|s| s.favorite)
        };
        self.upsert_creation_state_fenced(
            creation_id.clone(),
            gpui_telegram_proto::creations::UpsertCreationStateRequest {
                in_library: Some(true),
                favorite: Some(next_fav),
                progress_percent: None,
                state_json: None,
            },
            cx,
        );
        if let Some(cw) = self.community_workspace.clone() {
            cw.update(cx, |w, wcx| {
                if let Some(b) = w
                    .state
                    .moments
                    .books
                    .iter_mut()
                    .find(|b| b.creation_id == creation_id)
                {
                    b.favorited = next_fav;
                    wcx.notify();
                }
            });
        }
        self.push_moments_items_to_scenes_workspace(cx);
    }

    /// Shares any immersive browse item to a chat via the unified Forward modal.
    pub fn share_immersive_item_to_chat(
        &mut self,
        item_id: String,
        summary: String,
        cx: &mut Context<Self>,
    ) {
        self.handle_community_action(
            CommunityWorkspaceAction::SharePostToChat {
                post_id: item_id,
                summary,
            },
            cx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn build_moments_music_creation_request(
    raw_title: &str,
    author_name: &str,
    raw_album: &str,
    raw_genre: &str,
    raw_lyrics_or_style: &str,
    visibility: CreationVisibility,
    creator_bot_user_id: Option<i64>,
    creator_chat_id: Option<i64>,
    lang: &str,
) -> CreateCreationRequest {
    let title = {
        let t = raw_title.trim();
        if t.is_empty() {
            tr_str(lang, "未命名旋律", "Untitled Melody").to_string()
        } else {
            t.to_string()
        }
    };
    let album_title = {
        let a = raw_album.trim();
        if a.is_empty() {
            title.clone()
        } else {
            a.to_string()
        }
    };
    let genre = {
        let g = raw_genre.trim();
        if g.is_empty() {
            "Ambient Pop".to_string()
        } else {
            g.to_string()
        }
    };
    let lyrics: Vec<SyncedLyricLine> = raw_lyrics_or_style
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .enumerate()
        .map(|(i, line)| SyncedLyricLine {
            timestamp_ms: (i as u32) * 3_500,
            text: line.to_string(),
        })
        .collect();

    let instruments = vec![
        InstrumentSpec {
            channel: 0,
            name: "Lead Piano".to_string(),
            waveform: SynthWaveform::Piano,
            gain: 0.78,
            pan: -0.1,
        },
        InstrumentSpec {
            channel: 1,
            name: "Warm Pad".to_string(),
            waveform: SynthWaveform::Pad,
            gain: 0.45,
            pan: 0.15,
        },
        InstrumentSpec {
            channel: 2,
            name: "Sub Bass".to_string(),
            waveform: SynthWaveform::Bass,
            gain: 0.55,
            pan: 0.0,
        },
    ];
    let melody_pitches: [u8; 16] = [
        60, 64, 67, 72, 71, 67, 64, 62, 60, 64, 69, 67, 64, 62, 64, 60,
    ];
    let melody_notes: Vec<NoteEvent> = melody_pitches
        .iter()
        .enumerate()
        .map(|(idx, &midi)| NoteEvent {
            midi_note: midi,
            start_beat: (idx as f32) * 2.0,
            duration_beats: 1.75,
            velocity: 92,
            channel: 0,
        })
        .collect();
    let chord_progression = vec![
        ChordEvent {
            symbol: "C".to_string(),
            start_beat: 0.0,
            duration_beats: 8.0,
            velocity: 74,
            channel: Some(1),
        },
        ChordEvent {
            symbol: "G".to_string(),
            start_beat: 8.0,
            duration_beats: 8.0,
            velocity: 74,
            channel: Some(1),
        },
        ChordEvent {
            symbol: "Am".to_string(),
            start_beat: 16.0,
            duration_beats: 8.0,
            velocity: 74,
            channel: Some(1),
        },
        ChordEvent {
            symbol: "F".to_string(),
            start_beat: 24.0,
            duration_beats: 8.0,
            velocity: 74,
            channel: Some(1),
        },
    ];
    let track = MusicTrack {
        track_id: format!("tr_{}", chrono::Utc::now().timestamp_millis()),
        track_number: 1,
        title: title.clone(),
        duration_secs: 24,
        bpm: 96,
        musical_key: "C major".to_string(),
        instruments,
        melody_notes,
        chord_progression,
        lyrics,
        audio_media_file_id: None,
        waveform_5bit: vec![
            8, 12, 18, 22, 19, 25, 28, 24, 17, 21, 26, 30, 25, 20, 16, 12,
        ],
    };
    let summary = if !raw_lyrics_or_style.trim().is_empty() {
        raw_lyrics_or_style.trim().chars().take(180).collect()
    } else {
        format!("{author_name} · {album_title} ({genre})")
    };
    CreateCreationRequest {
        kind: CreationKind::Music,
        title,
        subtitle: album_title.clone(),
        summary,
        author_display_name: author_name.to_string(),
        language: if lang.starts_with("zh") {
            "zh-CN".to_string()
        } else {
            "en-US".to_string()
        },
        genres: vec![genre.clone()],
        tags: vec!["moments".to_string(), genre.clone()],
        cover: CoverArtwork {
            gradient_start_hex: "#07C160".to_string(),
            gradient_end_hex: "#0F172A".to_string(),
            accent_hex: "#22C55E".to_string(),
            icon_emoji: "♪".to_string(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        age_rating: "4+".to_string(),
        visibility,
        creator_bot_user_id: creator_bot_user_id.filter(|&id| id > 0),
        creator_chat_id: creator_chat_id.filter(|&id| id > 0),
        payload: CreationPayload::Music(MusicPayload {
            artist: author_name.to_string(),
            album_title,
            release_year: 2026,
            primary_genre: genre,
            mood_tags: vec!["melodic".to_string()],
            bpm: 96,
            musical_key: "C major".to_string(),
            time_signature: "4/4".to_string(),
            total_duration_secs: 24,
            tracks: vec![track],
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_moments_book_creation_request(
    raw_title: &str,
    author_name: &str,
    raw_summary: &str,
    raw_chapter_title: &str,
    raw_chapter_content: &str,
    visibility: CreationVisibility,
    creator_bot_user_id: Option<i64>,
    creator_chat_id: Option<i64>,
    lang: &str,
) -> CreateCreationRequest {
    let title = {
        let t = raw_title.trim();
        if t.is_empty() {
            tr_str(lang, "未命名新书", "Untitled Book").to_string()
        } else {
            t.to_string()
        }
    };
    let chapter_title = {
        let c = raw_chapter_title.trim();
        if c.is_empty() {
            tr_str(lang, "第一章", "Chapter 1").to_string()
        } else {
            c.to_string()
        }
    };
    let mut paragraphs: Vec<String> = raw_chapter_content
        .split('\n')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if paragraphs.is_empty() && !raw_summary.trim().is_empty() {
        paragraphs.push(raw_summary.trim().to_string());
    }
    let char_total: usize = paragraphs.iter().map(|p| p.chars().count()).sum();
    if char_total < 60 {
        paragraphs.push(if lang.starts_with("zh") {
            format!(
                "《{title}》由 {author_name} 创作并发布于 Fabushi 动态图书专栏。本书围绕核心主题娓娓道来，适合在碎片时间或安静午后沉浸阅读。"
            )
        } else {
            format!(
                "\"{title}\" is authored by {author_name} and published on Fabushi Moments Books, exploring its core narrative with thoughtful detail."
            )
        });
    }
    let blocks: Vec<BookRichBlock> = paragraphs
        .iter()
        .map(|p| BookRichBlock::Paragraph { text: p.clone() })
        .collect();
    let word_count: u32 = paragraphs
        .iter()
        .map(|p| p.chars().count() as u32)
        .sum::<u32>()
        .max(1);
    let estimated_read_mins = (word_count / 350).max(1);
    let summary = if !raw_summary.trim().is_empty() {
        raw_summary.trim().to_string()
    } else {
        paragraphs
            .first()
            .cloned()
            .unwrap_or_else(|| title.clone())
            .chars()
            .take(180)
            .collect()
    };

    CreateCreationRequest {
        kind: CreationKind::Book,
        title,
        subtitle: chapter_title.clone(),
        summary: summary.clone(),
        author_display_name: author_name.to_string(),
        language: if lang.starts_with("zh") {
            "zh-CN".to_string()
        } else {
            "en-US".to_string()
        },
        genres: vec!["Reading".to_string()],
        tags: vec!["moments".to_string(), "book".to_string()],
        cover: CoverArtwork {
            gradient_start_hex: "#D97706".to_string(),
            gradient_end_hex: "#1C1917".to_string(),
            accent_hex: "#F59E0B".to_string(),
            icon_emoji: "📖".to_string(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        age_rating: "4+".to_string(),
        visibility,
        creator_bot_user_id: creator_bot_user_id.filter(|&id| id > 0),
        creator_chat_id: creator_chat_id.filter(|&id| id > 0),
        payload: CreationPayload::Book(BookPayload {
            author: author_name.to_string(),
            series_name: None,
            series_index: None,
            blurb: summary,
            estimated_read_mins,
            word_count,
            chapters: vec![BookChapter {
                chapter_id: "ch_1".to_string(),
                chapter_number: 1,
                title: chapter_title,
                subtitle: None,
                pages: vec![BookPage {
                    page_number: 1,
                    blocks,
                }],
            }],
        }),
    }
}

fn upsert_shop_goods_cache(cache: &mut Vec<FabushiShopGoodsDto>, item: FabushiShopGoodsDto) {
    if let Some(slot) = cache.iter_mut().find(|g| g.id == item.id) {
        *slot = item;
    } else {
        cache.insert(0, item);
    }
}

fn build_local_fallback_shop_goods(
    req: &CreateShopGoodsRequest,
    owner_user_id: i64,
    default_seller_name: &str,
) -> FabushiShopGoodsDto {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let seller_kind = req
        .seller_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SHOP_SELLER_KIND)
        .to_string();
    let seller_actor_id = if seller_kind.eq_ignore_ascii_case("bot") {
        if let Some(ref bid) = req.seller_bot_id {
            format!("bot:{bid}")
        } else {
            format!("user:{owner_user_id}")
        }
    } else {
        format!("user:{owner_user_id}")
    };
    let seller_name = req
        .seller_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_seller_name)
        .to_string();
    let currency = if req.currency.trim().is_empty() {
        DEFAULT_SHOP_CURRENCY.to_string()
    } else {
        req.currency.trim().to_ascii_uppercase()
    };
    let category = req
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SHOP_GOODS_CATEGORY)
        .to_string();
    FabushiShopGoodsDto {
        id: format!("local_goods_{now_ms}"),
        owner_user_id,
        seller_actor_id,
        seller_kind,
        seller_bot_id: req.seller_bot_id.clone(),
        seller_name,
        seller_avatar_url: req.seller_avatar_url.clone(),
        title: req.title.trim().to_string(),
        description: req.description.trim().to_string(),
        price_cents: req.price_cents.max(0),
        currency,
        stock: req.stock.max(0),
        status: req.status.unwrap_or(FabushiShopGoodsStatus::OnSale),
        category,
        cover_image_url: req.cover_image_url.clone(),
        images: req.images.clone(),
        sales_count: 0,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        visibility: req.visibility,
        moderation_status: None,
        moderation_summary: None,
    }
}

fn apply_shop_goods_patch_local(
    target: &mut FabushiShopGoodsDto,
    req: &UpdateShopGoodsRequest,
) {
    if let Some(vis) = req.visibility {
        target.visibility = vis;
    }
    if let Some(ref t) = req.title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            target.title = trimmed.to_string();
        }
    }
    if let Some(ref d) = req.description {
        target.description = d.trim().to_string();
    }
    if let Some(p) = req.price_cents {
        target.price_cents = p.max(0);
    }
    if let Some(ref cur) = req.currency {
        let trimmed = cur.trim();
        if !trimmed.is_empty() {
            target.currency = trimmed.to_ascii_uppercase();
        }
    }
    if let Some(s) = req.stock {
        target.stock = s.max(0);
    }
    if let Some(st) = req.status {
        target.status = st;
    }
    if let Some(ref cat) = req.category {
        let trimmed = cat.trim();
        if !trimmed.is_empty() {
            target.category = trimmed.to_string();
        }
    }
    if let Some(ref img) = req.cover_image_url {
        let trimmed = img.trim();
        target.cover_image_url = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(ref imgs) = req.images {
        target.images = imgs.clone();
    }
    target.updated_at_ms = chrono::Utc::now().timestamp_millis();
}

