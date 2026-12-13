//! Root `Entity<CommunityWorkspace>`: 3/2/1-column adaptive shell, Tokio async facade bridge,
//! centralized English + CJK IME contract, progressive Escape cascade, popover overlay layer,
//! and genuine live-data secondary routes (`PostDetail`, `CommunityPage`, `ActorProfile`,
//! `Explore`, `Notifications`, `BookmarksLists`, `ModQueue`, `BotStudio`).

use std::sync::Arc;

use fabushi_harness::feed::{
    CreateFeedPostInput, FabushiFeedService, FeedActionKind, FeedDriverError, FeedEvent,
    FeedGenerationOutcome, FeedGenerationStage, FeedPreviewCard, FeedRankedItem, FeedSnapshot,
    FeedSourceLink, FeedTriggerKind, MomentsListFilter, UpdateFeedPostPatch, UserContentSignal,
    UserContentSignalKind, extract_interest_topics,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::{
    CommunityClientFacade, TelegramBotSyncInput, TelegramClient, TelegramHumanSyncInput,
};
use gpui_telegram_community::validate_create_comment_request;
use gpui_telegram_proto::community_contracts::{
    ActorFilter, CommentSort, CommunityIdentitiesResponse, CommunityPollVoteRequest,
    CommunityPostDto, CommunitySearchRequestDto, CommunitySearchTab, CreateCommentRequest,
    CreatePostRequest, EngagementSignalKind, FeedItemDto, FeedRequestDto, FeedSort, FeedTab,
    GiveAwardRequest, MarkNotificationsReadRequest, ModActionKind, ModActionRequest, PostFormat,
    PostStatus, RecordSignalRequest, RepostRequest, TimeWindow, VoteRequest,
};

use crate::components::ui::text_input_controller::{
    delete_prev_word, pop_last_char, sanitize_paste_text,
};
use crate::i18n::tr_str;
use crate::theme::{tg_icon_rgba, IconName, TdesktopThemePalette};
use crate::views::stage::entities_render::RichTextAction;

use super::actor_profile_view::{
    render_actor_profile_view, render_cant_subscribe_prompt_modal, render_edit_profile_modal,
};
use super::bookmarks_lists_view::{
    render_bookmarks_lists_view, render_custom_feed_register_modal,
    render_starter_pack_wizard_modal,
};
use super::bot_studio_view::{render_bot_studio_view, BotStudioPanelTab};
use super::community_page_view::{
    render_bsky_custom_feed_view, render_bsky_starter_pack_view, render_community_page_view,
    render_create_community_modal,
};
use super::composer_modal::{compute_composer_autocomplete, render_composer_modal};
use super::editorial_feed::{extract_domain_label, is_safe_http_url};
use super::editorial_feed_controls::{
    format_deadline_input_ms, parse_deadline_input_ms, EditorialActionKind, EditorialBotProfile,
    EditorialFeedDisplayMode, EditorialFeedFilter, EditorialPostItem, EditorialPreviewCard,
    EditorialScheduleInfo, EditorialSourceLink, EditorialTasteSummary, DEFAULT_EDITORIAL_BRIEF,
};
use super::explore_search_view::{
    build_search_request, filter_search_result_by_operators, render_advanced_search_modal,
    render_explore_search_view,
};
use super::feed_view::{
    render_algo_tuner_popover, render_feed_view, render_quick_post_community_picker_popover,
};
use super::left_nav::{render_compact_top_nav, render_left_nav};
use super::mod_queue_view::{render_bsky_report_dialog_modal, render_mod_queue_view};
use super::moments_view::render_moments_surface;
use super::notifications_view::render_notifications_view;
use super::post_card::{
    render_award_popover, render_explain_popover, render_quote_popover,
};
use super::post_detail_view::{
    render_comment_award_popover, render_post_detail_view, render_summon_bot_picker_popover,
};
use super::right_rail::render_right_rail;
use super::shared_widgets::{
    render_identity_switcher_popover, BlueskyPalette, BlueskyThemeMode,
};
use super::state::{
    sanitize_algo_prefs, ActiveCommunityInput, BlueskyBreakpoint, BlueskyFontScale,
    BlueskyLayoutSpec, BlueskyThemeVariant, BookmarksListsSection, BskyPostLabel,
    BskyThreadgateMode, CommunityLayoutMode, CommunityModal, CommunityPopover, CommunityRoute,
    CommunityWorkspaceAction, CommunityWorkspaceState, FeedDensity, ModConsoleTab,
};

pub(super) async fn run_on_community_tokio<F, T>(
    handle: &tokio::runtime::Handle,
    fut: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = futures::channel::oneshot::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.await
        .map_err(|_| "community tokio task cancelled".to_string())
}

/// Root GPUI desktop view for the WeChat-Moments-style Social Moments (`动态`) & legacy Community workspace.
pub struct CommunityWorkspace {
    pub client: Arc<TelegramClient>,
    pub facade: CommunityClientFacade,
    pub feed_service: Option<Arc<FabushiFeedService>>,
    pub proactive_service: Option<Arc<fabushi_harness::FabushiProactiveService>>,
    feed_event_sub_gen: u64,
    pub media_base_url: String,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub state: CommunityWorkspaceState,
    pub feed_scroll_handle: ScrollHandle,
    pub left_nav_scroll_handle: ScrollHandle,
    pub right_rail_scroll_handle: ScrollHandle,
    pub detail_scroll_handle: ScrollHandle,
    pub focus_handle: FocusHandle,
    pub host_sidebar_width_px: f32,
    pub last_layout_mode: CommunityLayoutMode,
    /// Host `AppShell` authentication state (`true` by default for standalone unit tests;
    /// synchronized live by `AppShell` on creation, sign-in, and sign-out).
    pub host_authenticated: bool,
    pending_actions: Vec<CommunityWorkspaceAction>,
}

impl CommunityWorkspace {
    pub fn new(
        client: Arc<TelegramClient>,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let facade = client.community().clone();
        let media_base_url = client.http_client.base_url.clone();
        let mut state = CommunityWorkspaceState::default();
        state.runtime_mode = facade.runtime_mode();
        if let Some(aid) = facade.active_actor_id() {
            state.active_actor_id = aid;
        }
        let mut ws = Self {
            client,
            facade,
            feed_service: None,
            proactive_service: None,
            feed_event_sub_gen: 0,
            media_base_url,
            palette: super::shared_widgets::community_openbot_palette(palette),
            language_id: language_id.into(),
            state,
            feed_scroll_handle: ScrollHandle::new(),
            left_nav_scroll_handle: ScrollHandle::new(),
            right_rail_scroll_handle: ScrollHandle::new(),
            detail_scroll_handle: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            host_sidebar_width_px: 288.0,
            last_layout_mode: CommunityLayoutMode::ThreeColumn,
            host_authenticated: true,
            pending_actions: Vec::new(),
        };
        ws.bootstrap_initial_load(cx);
        ws
    }

    pub fn set_host_authenticated(&mut self, authenticated: bool) {
        self.host_authenticated = authenticated;
    }

    pub(crate) fn require_host_auth_for_write(
        &mut self,
        zh_title: &str,
        en_title: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.host_authenticated {
            true
        } else {
            self.emit_action(
                CommunityWorkspaceAction::RequestLogin {
                    zh_title: zh_title.to_string(),
                    en_title: en_title.to_string(),
                },
                cx,
            );
            false
        }
    }

    pub fn emit_action(&mut self, action: CommunityWorkspaceAction, cx: &mut Context<Self>) {
        self.pending_actions.push(action);
        cx.notify();
    }

    pub fn take_pending_actions(&mut self) -> Vec<CommunityWorkspaceAction> {
        std::mem::take(&mut self.pending_actions)
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = super::shared_widgets::community_openbot_palette(palette);
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.language_id = lang_id.into();
    }

    pub fn sync_theme_and_locale(
        &mut self,
        palette: TdesktopThemePalette,
        lang_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.palette = super::shared_widgets::community_openbot_palette(palette);
        self.language_id = lang_id.into();
        cx.notify();
    }

    pub fn set_host_sidebar_width(&mut self, width_px: f32) {
        self.host_sidebar_width_px = width_px.max(0.0);
    }

    pub fn apply_identities_response(
        &mut self,
        resp: CommunityIdentitiesResponse,
        cx: &mut Context<Self>,
    ) {
        let prev_active = self.state.active_actor_id.clone();
        if !resp.active_actor_id.is_empty() {
            self.state.active_actor_id = resp.active_actor_id.clone();
            self.facade
                .set_active_actor_id(Some(resp.active_actor_id.clone()));
        } else if let Some(ref h) = resp.human_actor {
            self.state.active_actor_id = h.actor_id.clone();
            self.facade.set_active_actor_id(Some(h.actor_id.clone()));
        }
        self.state.identities = Some(resp);
        self.state.runtime_mode = self.facade.runtime_mode();
        self.ensure_bot_studio_selected_hydrated(cx);
        if prev_active != self.state.active_actor_id && !self.state.active_actor_id.is_empty() {
            self.load_feed(cx);
        }
        cx.notify();
    }

    pub(super) fn ensure_bot_studio_selected_hydrated(&mut self, cx: &mut Context<Self>) {
        if self.state.route != CommunityRoute::BotStudio {
            return;
        }
        if let Some(bot) = self.resolve_selected_owned_bot() {
            if self.state.bot_studio_edit.actor_id.is_empty() {
                self.state.bot_studio_selected_bot_id = Some(bot.actor_id.clone());
                self.ensure_bot_studio_edit_hydrated(&bot);
                cx.notify();
            } else if self.state.bot_studio_selected_bot_id.as_deref()
                != Some(bot.actor_id.as_str())
                || self.state.bot_studio_edit.actor_id != bot.actor_id
            {
                self.select_bot_for_studio(bot, cx);
            }
        }
    }

    /// Synchronously seeds known owned Human/Bot actor IDs (e.g. from `AppShell`) so
    /// [`Self::is_viewer_owned_actor`] recognizes owned Bots immediately during cold mount
    /// before async `sync_identities` resolves.
    pub fn set_known_owned_actor_ids(&mut self, ids: impl IntoIterator<Item = String>) {
        self.state.known_owned_actor_ids.clear();
        for id in ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                self.state.known_owned_actor_ids.insert(trimmed.to_string());
            }
        }
    }

    pub fn sync_identities(
        &mut self,
        human: TelegramHumanSyncInput,
        owned_bots: Vec<TelegramBotSyncInput>,
        cx: &mut Context<Self>,
    ) {
        if human.user_id > 0 {
            self.state
                .known_owned_actor_ids
                .insert(format!("u:{}", human.user_id));
        }
        for b in &owned_bots {
            if b.bot_user_id > 0 {
                self.state
                    .known_owned_actor_ids
                    .insert(format!("b:{}", b.bot_user_id));
            }
        }
        self.state.identities_gen = self.state.identities_gen.wrapping_add(1);
        self.state.identities_loading = true;
        let my_id_gen = self.state.identities_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.sync_identities(&human, &owned_bots).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.identities_gen != my_id_gen {
                    return;
                }
                this.state.identities_loading = false;
                if let Ok(Ok(mut ids)) = res {
                    if !this.state.active_actor_id.is_empty() {
                        ids.active_actor_id = this.state.active_actor_id.clone();
                    }
                    if this.state.actor_switch_gen != my_actor_gen
                        && !this.state.active_actor_id.is_empty()
                    {
                        this.state.identities = Some(ids);
                        this.state.runtime_mode = this.facade.runtime_mode();
                        this.ensure_bot_studio_selected_hydrated(cx);
                        cx.notify();
                        return;
                    }
                    this.apply_identities_response(ids, cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn reload_identities(&mut self, cx: &mut Context<Self>) {
        self.state.identities_gen = self.state.identities_gen.wrapping_add(1);
        self.state.identities_loading = true;
        let my_id_gen = self.state.identities_gen;
        let facade = self.facade.clone();
        let rt_handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res =
                run_on_community_tokio(&rt_handle, async move { facade.get_identities().await })
                    .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.identities_gen != my_id_gen {
                    return;
                }
                this.state.identities_loading = false;
                if let Ok(Ok(mut id_resp)) = res {
                    if this.state.active_actor_id.is_empty() && !id_resp.active_actor_id.is_empty()
                    {
                        this.state.active_actor_id = id_resp.active_actor_id.clone();
                        this.facade
                            .set_active_actor_id(Some(id_resp.active_actor_id.clone()));
                    } else if !this.state.active_actor_id.is_empty() {
                        id_resp.active_actor_id = this.state.active_actor_id.clone();
                    }
                    this.state.identities = Some(id_resp);
                    this.ensure_bot_studio_selected_hydrated(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_identities_if_loading_or_empty(&mut self, cx: &mut Context<Self>) {
        if self.state.identities_loading || self.state.identities.is_none() {
            self.reload_identities(cx);
        }
    }
}

impl CommunityWorkspace {
    /// Loads identities, algo prefs, initial feed, communities, lists, trending, notifications,
    /// and recommended Human+Bot actors in parallel on Tokio without blocking the GPUI thread.
    pub fn bootstrap_initial_load(&mut self, cx: &mut Context<Self>) {
        self.load_feed(cx);
        self.state.identities_gen = self.state.identities_gen.wrapping_add(1);
        self.state.identities_loading = true;
        let my_id_gen = self.state.identities_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        self.state.communities_gen = self.state.communities_gen.wrapping_add(1);
        self.state.communities_loading = true;
        let my_comm_gen = self.state.communities_gen;
        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        let my_lists_gen = self.state.lists_gen;
        self.state.algo_prefs_gen = self.state.algo_prefs_gen.wrapping_add(1);
        let my_algo_gen = self.state.algo_prefs_gen;
        self.state.notifications_gen = self.state.notifications_gen.wrapping_add(1);
        let my_notif_gen = self.state.notifications_gen;
        self.state.notifications_loading = false;
        self.state.recommended_actors_gen = self.state.recommended_actors_gen.wrapping_add(1);
        self.state.recommended_actors_loading = true;
        let my_rec_gen = self.state.recommended_actors_gen;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let ids = facade.get_identities().await.ok();
                let prefs = facade.get_algo_prefs().await.ok();
                let comms = facade.list_communities(None, Some(40)).await.ok();
                let lists = facade.list_lists().await.ok();
                let trending = facade.get_trending(Some(10)).await.ok();
                let notifs = facade.get_notifications(None, Some(30), None).await.ok();
                let bot_search = facade
                    .search(&CommunitySearchRequestDto {
                        query: String::new(),
                        tab: CommunitySearchTab::Bots,
                        limit: 8,
                        ..Default::default()
                    })
                    .await
                    .ok();
                let people_search = facade
                    .search(&CommunitySearchRequestDto {
                        query: String::new(),
                        tab: CommunitySearchTab::People,
                        limit: 8,
                        ..Default::default()
                    })
                    .await
                    .ok();
                let mode = facade.runtime_mode();
                (ids, prefs, comms, lists, trending, notifs, bot_search, people_search, mode)
            })
            .await;

            match res {
                Ok((ids, prefs, comms, lists, trending, notifs, bots, people, mode)) => {
                    let _ = weak.update(app, |this, cx| {
                        this.state.runtime_mode = mode;
                        if this.state.identities_gen == my_id_gen {
                            this.state.identities_loading = false;
                            if let Some(mut id_resp) = ids {
                                if this.state.active_actor_id.is_empty()
                                    && !id_resp.active_actor_id.is_empty()
                                {
                                    this.state.active_actor_id = id_resp.active_actor_id.clone();
                                    this.facade
                                        .set_active_actor_id(Some(id_resp.active_actor_id.clone()));
                                } else if !this.state.active_actor_id.is_empty() {
                                    id_resp.active_actor_id = this.state.active_actor_id.clone();
                                }
                                this.state.identities = Some(id_resp);
                                this.ensure_bot_studio_selected_hydrated(cx);
                            }
                        }
                        if this.state.algo_prefs_gen == my_algo_gen {
                            if let Some(p) = prefs {
                                let clean = sanitize_algo_prefs(&p);
                                this.state.algo_prefs = clean.clone();
                                this.state.algo_draft = clean;
                            }
                        }
                        if this.state.communities_gen == my_comm_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.communities_loading = false;
                            if let Some(mut c) = comms {
                                for comm in &mut c.communities {
                                    this.state.overlay_in_flight_community_mutations(comm);
                                }
                                this.state.communities = c.communities;
                            }
                        }
                        if this.state.lists_gen == my_lists_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            if let Some(l) = lists {
                                this.state.merge_refreshed_lists(l.lists);
                            }
                        }
                        if let Some(t) = trending {
                            this.state.trending = t.topics;
                        }
                        if this.state.notifications_gen == my_notif_gen {
                            this.state.notifications_loading = false;
                            if let Some(n) = notifs {
                                let unread = n.unread_count.min(u32::MAX as u64) as u32;
                                this.state.notifications = n.notifications;
                                this.state.unread_notifications = unread;
                                this.emit_action(
                                    CommunityWorkspaceAction::UnreadCountChanged(unread),
                                    cx,
                                );
                            }
                        }
                        let mut rec = Vec::new();
                        if let Some(b) = bots {
                            rec.extend(b.actors);
                        }
                        if let Some(p) = people {
                            for a in p.actors {
                                if !rec.iter().any(|x| x.actor_id == a.actor_id) {
                                    rec.push(a);
                                }
                            }
                        }
                        if this.state.recommended_actors_gen == my_rec_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.recommended_actors_loading = false;
                            if !rec.is_empty() {
                                for a in &mut rec {
                                    this.state.overlay_in_flight_actor_mutations(a);
                                }
                                this.state.recommended_actors = rec;
                            }
                        }
                        cx.notify();
                    });
                }
                Err(_) => {
                    let _ = weak.update(app, |this, cx| {
                        if this.state.identities_gen == my_id_gen {
                            this.state.identities_loading = false;
                        }
                        if this.state.communities_gen == my_comm_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.communities_loading = false;
                        }
                        if this.state.recommended_actors_gen == my_rec_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.recommended_actors_loading = false;
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Returns `true` if `actor_id` belongs to the viewer's active identity, human identity,
    /// or any owned Bot identity (preventing self-authored WS events from inflating unread badges).
    pub fn is_viewer_owned_actor(&self, actor_id: &str) -> bool {
        let aid = actor_id.trim();
        if aid.is_empty() {
            return false;
        }
        if !self.state.active_actor_id.is_empty() && aid == self.state.active_actor_id {
            return true;
        }
        if self.state.known_owned_actor_ids.contains(aid) {
            return true;
        }
        if let Some(ref ids) = self.state.identities {
            if !ids.active_actor_id.is_empty() && aid == ids.active_actor_id {
                return true;
            }
            if ids.human_actor.as_ref().is_some_and(|h| h.actor_id == aid) {
                return true;
            }
            if ids.bot_actors.iter().any(|b| b.actor_id == aid) {
                return true;
            }
            if ids.all_actors.iter().any(|a| a.actor_id == aid) {
                return true;
            }
        }
        false
    }

    /// Handles a live WebSocket or local runtime `CommunityEvent`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_realtime_event(
        &mut self,
        event_kind: &str,
        _community_id: Option<&str>,
        post_id: Option<&str>,
        _comment_id: Option<&str>,
        actor_id: Option<&str>,
        payload_json: &str,
        _timestamp_ms: i64,
        cx: &mut Context<Self>,
    ) {
        let kind = event_kind.trim().to_ascii_lowercase();
        if kind.is_empty() {
            return;
        }
        let _parsed = serde_json::from_str::<serde_json::Value>(payload_json).ok();
        let is_self = actor_id.is_some_and(|a| self.is_viewer_owned_actor(a));

        match kind.as_str() {
            "post_created" | "post_published" | "commit_post" | "bsky_post_created" => {
                if !is_self {
                    self.state.pending_ws_new_posts =
                        self.state.pending_ws_new_posts.saturating_add(1);
                    self.state.bsky_has_new_posts = true;
                    if let Some(first) = self.state.bsky_pinned_feeds.first_mut() {
                        first.unread_dot = true;
                    }
                } else {
                    let already_in_feed = post_id.is_some_and(|pid| {
                        self.state
                            .feed_items
                            .iter()
                            .any(|it| it.post.post_id == pid)
                    });
                    if !already_in_feed {
                        self.load_feed(cx);
                        match self.state.route.clone() {
                            CommunityRoute::CommunityPage(slug) => {
                                self.load_community_page(slug, cx);
                            }
                            CommunityRoute::ActorProfile(handle) => {
                                self.load_actor_profile(handle, cx);
                            }
                            _ => {}
                        }
                    }
                }
            }
            "mention" | "reply" | "comment_created" | "award" | "notification"
            | "notification_created" | "bot_replied" | "bot_reply" | "follow" | "bsky_like"
            | "bsky_repost" | "bsky_reply" | "bsky_mention" | "bsky_follow" => {
                if !is_self {
                    self.state.unread_notifications =
                        self.state.unread_notifications.saturating_add(1);
                    self.state.bsky_notif_refresh_pill_visible = true;
                    let next = self.state.unread_notifications;
                    self.emit_action(CommunityWorkspaceAction::UnreadCountChanged(next), cx);
                }
                if let (CommunityRoute::PostDetail(open_pid), Some(ev_pid)) =
                    (&self.state.route, post_id)
                {
                    if open_pid == ev_pid {
                        let pid = open_pid.clone();
                        self.load_post_detail(pid, cx);
                    }
                }
            }
            "label_emitted" => {
                if let Some(pid) = post_id {
                    let val = _parsed
                        .as_ref()
                        .and_then(|v| v.get("val").and_then(|s| s.as_str()))
                        .unwrap_or("!warn")
                        .to_string();
                    let labeler = _parsed
                        .as_ref()
                        .and_then(|v| v.get("labeler").and_then(|s| s.as_str()))
                        .unwrap_or("Ozone Moderation")
                        .to_string();
                    let no_override = _parsed
                        .as_ref()
                        .and_then(|v| v.get("no_override").and_then(|b| b.as_bool()))
                        .unwrap_or(
                            val.eq_ignore_ascii_case("!hide")
                                || val.eq_ignore_ascii_case("!takedown")
                                || val.eq_ignore_ascii_case("!suspend"),
                        );
                    let ov = self.state.bsky_post_overlay_mut(pid);
                    if !ov.labels.iter().any(|l| l.val == val) {
                        ov.labels.push(BskyPostLabel {
                            val,
                            src_did: actor_id.unwrap_or("did:plc:ozone").to_string(),
                            labeler_name: labeler,
                            no_override,
                            is_self_label: false,
                        });
                    }
                }
            }
            "vote_updated" | "poll_voted" => {
                if let (CommunityRoute::PostDetail(open_pid), Some(ev_pid)) =
                    (&self.state.route, post_id)
                {
                    if open_pid == ev_pid {
                        let pid = open_pid.clone();
                        self.load_post_detail(pid, cx);
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Centralized English + CJK IME & Progressive Escape Contract
    // -------------------------------------------------------------------------

    pub fn has_focused_text_input(&self) -> bool {
        self.state.active_input != ActiveCommunityInput::None
    }

    pub fn active_input_text(&self) -> String {
        self.state.active_input_text().to_string()
    }

    pub fn active_input_ime_preedit(&self) -> Option<String> {
        self.state.ime_preedit.clone()
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>, cx: &mut Context<Self>) {
        self.state.ime_preedit = preedit
            .filter(|p| !p.is_empty())
            .map(ToString::to_string);
        cx.notify();
    }

    pub fn active_input_generation(&self) -> u64 {
        self.state.input_generation
    }

    pub fn clear_active_input(&mut self, cx: &mut Context<Self>) {
        self.state.ime_preedit = None;
        if let Some(buf) = self.state.active_input_text_mut() {
            buf.clear();
        }
        cx.notify();
    }

    pub fn is_active_input_multiline(&self) -> bool {
        self.state.active_input.allows_newlines()
    }

    pub fn set_active_input_text(&mut self, next: String, cx: &mut Context<Self>) -> bool {
        if self.state.active_input == ActiveCommunityInput::None {
            return false;
        }
        self.state.ime_preedit = None;
        if self.state.active_input == ActiveCommunityInput::QuickPostBody {
            self.state.quick_post_validation_error = None;
        } else if self.state.active_input.is_composer_input() {
            self.state.composer.validation_error = None;
            if self.state.active_input == ActiveCommunityInput::ComposerBody {
                self.state.composer.autocomplete_dismissed = false;
            }
        } else if self.state.active_input.is_create_comm_input() {
            self.state.create_community.error = None;
        } else if self.state.active_input.is_profile_edit_input() {
            self.state.edit_profile.error = None;
        } else if self.state.active_input.is_list_editor_input() {
            self.state.list_editor.error = None;
        } else if self.state.active_input.is_automod_input() {
            self.state.automod_draft.error = None;
        } else if self.state.active_input.is_bot_studio_create_input() {
            self.state.bot_studio_error = None;
        } else if self.state.active_input.is_bot_studio_edit_input() {
            self.state.bot_studio_edit.error = None;
        } else if self.state.active_input.is_report_dialog_input() {
            self.state.bsky_report_dialog_error = None;
        } else if matches!(
            self.state.active_input,
            ActiveCommunityInput::OzoneLabelVal | ActiveCommunityInput::OzoneComment
        ) {
            self.state.bsky_ozone_console.error = None;
        }
        if let Some(buf) = self.state.active_input_text_mut() {
            *buf = next;
        }
        cx.notify();
        true
    }

    pub fn blur_active_input(&mut self, cx: &mut Context<Self>) {
        self.state.blur_input();
        cx.notify();
    }

    pub fn insert_text_to_active_input(&mut self, raw_text: &str, cx: &mut Context<Self>) -> bool {
        if self.state.active_input == ActiveCommunityInput::None {
            return false;
        }
        let allow_nl = self.state.active_input.allows_newlines();
        let clean = if allow_nl {
            sanitize_paste_text(raw_text, true)
        } else {
            let flattened = raw_text
                .replace("\r\n", " ")
                .replace(['\r', '\n'], " ");
            sanitize_paste_text(&flattened, false)
        };
        self.state.ime_preedit = None;
        if clean.is_empty() {
            cx.notify();
            return true;
        }
        if self.state.active_input == ActiveCommunityInput::QuickPostBody {
            self.state.quick_post_validation_error = None;
        } else if self.state.active_input.is_composer_input() {
            self.state.composer.validation_error = None;
            if self.state.active_input == ActiveCommunityInput::ComposerBody {
                self.state.composer.autocomplete_dismissed = false;
            }
        } else if self.state.active_input.is_create_comm_input() {
            self.state.create_community.error = None;
        } else if self.state.active_input.is_profile_edit_input() {
            self.state.edit_profile.error = None;
        } else if self.state.active_input.is_list_editor_input() {
            self.state.list_editor.error = None;
        } else if self.state.active_input.is_automod_input() {
            self.state.automod_draft.error = None;
        } else if self.state.active_input.is_bot_studio_create_input() {
            self.state.bot_studio_error = None;
        } else if self.state.active_input.is_bot_studio_edit_input() {
            self.state.bot_studio_edit.error = None;
        } else if self.state.active_input.is_report_dialog_input() {
            self.state.bsky_report_dialog_error = None;
        } else if matches!(
            self.state.active_input,
            ActiveCommunityInput::OzoneLabelVal | ActiveCommunityInput::OzoneComment
        ) {
            self.state.bsky_ozone_console.error = None;
        }
        if let Some(buf) = self.state.active_input_text_mut() {
            buf.push_str(&clean);
        }
        cx.notify();
        true
    }

    pub fn handle_non_char_key_input(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = self.state.active_input;
        if target == ActiveCommunityInput::None {
            return false;
        }
        match key {
            "backspace" => {
                if target == ActiveCommunityInput::ComposerBody {
                    self.state.composer.autocomplete_dismissed = false;
                }
                if let Some(buf) = self.state.active_input_text_mut() {
                    if is_alt {
                        delete_prev_word(buf);
                    } else {
                        pop_last_char(buf);
                    }
                }
                cx.notify();
                true
            }
            "space" => {
                if target == ActiveCommunityInput::ComposerBody {
                    self.state.composer.autocomplete_dismissed = false;
                }
                if let Some(buf) = self.state.active_input_text_mut() {
                    buf.push(' ');
                }
                cx.notify();
                true
            }
            "enter" => {
                if is_shift && target.allows_newlines() {
                    if let Some(buf) = self.state.active_input_text_mut() {
                        buf.push('\n');
                    }
                    cx.notify();
                    return true;
                }
                match target {
                    ActiveCommunityInput::QuickPostBody | ActiveCommunityInput::QuickPostTitle => {
                        self.submit_quick_post(cx);
                    }
                    ActiveCommunityInput::RightRailSearch => {
                        let q = self.state.right_rail_search_draft.trim().to_string();
                        self.open_explore_with_query(q, cx);
                    }
                    ActiveCommunityInput::ExploreSearch => {
                        let q = self.state.explore_search_draft.trim().to_string();
                        self.state.explore_show_discovery = q.is_empty();
                        self.execute_search(q, self.state.search_tab, cx);
                    }
                    ActiveCommunityInput::DetailReply => {
                        self.submit_detail_reply(cx);
                    }
                    ActiveCommunityInput::DetailEditComment => {
                        self.submit_edit_comment(cx);
                    }
                    ActiveCommunityInput::DetailSummonPrompt => {
                        if let Some(CommunityPopover::SummonBotPicker(pid)) =
                            self.state.active_popover.clone()
                        {
                            let bid = self.state.detail_summon_bot_id.clone();
                            let prompt = Some(self.state.detail_summon_prompt.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let parent = self.state.detail_reply_parent_id.clone();
                            self.state.detail_summon_prompt.clear();
                            self.summon_bot_with_options(pid, bid, prompt, parent, cx);
                        }
                    }
                    ActiveCommunityInput::QuotePostNote => {
                        if let Some(CommunityPopover::QuotePost(pid)) =
                            self.state.active_popover.clone()
                        {
                            self.submit_quote_post(pid, cx);
                        }
                    }
                    ActiveCommunityInput::BotStudioName
                    | ActiveCommunityInput::BotStudioHandle
                    | ActiveCommunityInput::BotStudioPersona
                    | ActiveCommunityInput::BotStudioBadge
                    | ActiveCommunityInput::BotStudioModel
                    | ActiveCommunityInput::BotStudioCooldown
                    | ActiveCommunityInput::BotStudioMaxPostsPerHour => {
                        self.submit_register_bot(cx);
                    }
                    ActiveCommunityInput::BotStudioCustomCap => {
                        self.add_bot_studio_custom_capability(cx);
                    }
                    ActiveCommunityInput::BotStudioEditCustomCap => {
                        self.add_bot_studio_edit_custom_capability(cx);
                    }
                    ActiveCommunityInput::BotStudioEditName
                    | ActiveCommunityInput::BotStudioEditBadge
                    | ActiveCommunityInput::BotStudioEditModel => {
                        self.save_selected_bot_edits(cx);
                    }
                    ActiveCommunityInput::BookmarkNewFolder => {
                        self.create_bookmark_folder(cx);
                    }
                    ActiveCommunityInput::ListEditorName => {
                        self.submit_list_editor(cx);
                    }
                    ActiveCommunityInput::AutoModRuleName
                    | ActiveCommunityInput::AutoModRuleKeywords
                    | ActiveCommunityInput::AutoModRuleRegex
                    | ActiveCommunityInput::AutoModRuleMinKarma
                    | ActiveCommunityInput::AutoModRuleMaxLinks
                    | ActiveCommunityInput::AutoModRuleFlair => {
                        self.submit_add_automod_rule(cx);
                    }
                    ActiveCommunityInput::AutoModDryRunTitle => {
                        self.run_automod_dry_run(cx);
                    }
                    ActiveCommunityInput::ModReason | ActiveCommunityInput::ModFlair => {
                        self.state.blur_input();
                        cx.notify();
                    }
                    ActiveCommunityInput::ComposerBody
                    | ActiveCommunityInput::ComposerThreadPart(_)
                    | ActiveCommunityInput::CommunityWikiMarkdown
                    | ActiveCommunityInput::CommunityNewRuleDesc
                    | ActiveCommunityInput::CreateCommDescription
                    | ActiveCommunityInput::ProfileEditBio
                    | ActiveCommunityInput::ProfileEditBotPersona
                    | ActiveCommunityInput::ListEditorDesc
                    | ActiveCommunityInput::AutoModRuleReply
                    | ActiveCommunityInput::AutoModDryRunBody
                    | ActiveCommunityInput::BotStudioBio
                    | ActiveCommunityInput::BotStudioEditBio
                    | ActiveCommunityInput::BotStudioEditPersona
                    | ActiveCommunityInput::BotStudioTestPostBody
                    | ActiveCommunityInput::CustomFeedDesc
                    | ActiveCommunityInput::StarterPackDesc
                    | ActiveCommunityInput::ReportReason
                    | ActiveCommunityInput::OzoneComment => {
                        if let Some(buf) = self.state.active_input_text_mut() {
                            buf.push('\n');
                        }
                        cx.notify();
                    }
                    ActiveCommunityInput::ComposerBotPrompt => {
                        self.generate_bot_coauthor_suggestion(cx);
                    }
                    ActiveCommunityInput::ComposerTitle
                    | ActiveCommunityInput::ComposerLinkUrl
                    | ActiveCommunityInput::ComposerLinkTitle
                    | ActiveCommunityInput::ComposerLinkDesc
                    | ActiveCommunityInput::ComposerMediaUrl(_)
                    | ActiveCommunityInput::ComposerMediaAlt(_)
                    | ActiveCommunityInput::ComposerPollQuestion
                    | ActiveCommunityInput::ComposerPollOption(_)
                    | ActiveCommunityInput::ComposerScheduleMinutes
                    | ActiveCommunityInput::ComposerThreadPartAlt(_) => {
                        let status = if self.state.composer.schedule_enabled {
                            PostStatus::Scheduled
                        } else {
                            PostStatus::Published
                        };
                        self.submit_composer(status, cx);
                    }
                    ActiveCommunityInput::ComposerGifQuery => {
                        let q = self.state.composer.bsky.gif_query.trim().to_string();
                        if !q.is_empty() {
                            self.state.composer.bsky.gif_url =
                                Some(format!("https://media.tenor.com/search/{q}.gif"));
                        }
                        cx.notify();
                    }
                    ActiveCommunityInput::ComposerCustomFeedUri => {
                        let uri = self.state.composer.bsky.attached_feed_uri_input.trim().to_string();
                        if uri.starts_with("at://") {
                            self.state.composer.bsky.attached_feed_uri = Some(uri);
                        }
                        cx.notify();
                    }
                    ActiveCommunityInput::CommunityWikiSummary => {
                        if let Some(slug) = self
                            .state
                            .community_detail
                            .as_ref()
                            .map(|d| d.community.slug.clone())
                        {
                            self.save_community_wiki(slug, cx);
                        }
                    }
                    ActiveCommunityInput::CommunityNewRuleTitle => {
                        if let Some(slug) = self
                            .state
                            .community_detail
                            .as_ref()
                            .map(|d| d.community.slug.clone())
                        {
                            self.add_community_rule(slug, cx);
                        }
                    }
                    ActiveCommunityInput::CreateCommSlug
                    | ActiveCommunityInput::CreateCommName
                    | ActiveCommunityInput::CreateCommIconEmoji => {
                        self.submit_create_community(cx);
                    }
                    ActiveCommunityInput::ProfileEditDisplayName
                    | ActiveCommunityInput::ProfileEditPronouns
                    | ActiveCommunityInput::ProfileEditLocation
                    | ActiveCommunityInput::ProfileEditWebsite
                    | ActiveCommunityInput::ProfileEditBotBadge
                    | ActiveCommunityInput::ProfileEditBotModel => {
                        self.submit_edit_profile(cx);
                    }
                    ActiveCommunityInput::AdvSearchFrom
                    | ActiveCommunityInput::AdvSearchMentions
                    | ActiveCommunityInput::AdvSearchSince
                    | ActiveCommunityInput::AdvSearchUntil
                    | ActiveCommunityInput::AdvSearchDomain
                    | ActiveCommunityInput::AdvSearchLang => {
                        self.apply_advanced_search_modal(cx);
                    }
                    ActiveCommunityInput::CustomFeedServiceDid
                    | ActiveCommunityInput::CustomFeedRkey
                    | ActiveCommunityInput::CustomFeedDisplayName => {
                        self.submit_custom_feed_registration(cx);
                    }
                    ActiveCommunityInput::StarterPackName => {
                        self.advance_starter_pack_wizard_step(cx);
                    }
                    ActiveCommunityInput::ModMutedWord => {
                        self.add_bsky_muted_word_from_draft(cx);
                    }
                    ActiveCommunityInput::OzoneLabelVal => {
                        self.state.focus_input(ActiveCommunityInput::OzoneComment);
                        cx.notify();
                    }
                    ActiveCommunityInput::AtprotoNewHandle => {
                        self.submit_atproto_handle_update(cx);
                    }
                    ActiveCommunityInput::AtprotoAppPassName => {
                        self.submit_create_app_password(cx);
                    }
                    ActiveCommunityInput::EditorialBrief => {
                        self.save_editorial_brief(cx);
                    }
                    ActiveCommunityInput::EditorialTopicPrompt => {
                        self.trigger_editorial_generate_now(cx);
                    }
                    ActiveCommunityInput::EditorialManualTitle => {
                        self.state.focus_input(ActiveCommunityInput::EditorialManualBody);
                        cx.notify();
                    }
                    ActiveCommunityInput::EditorialManualBody
                    | ActiveCommunityInput::EditorialManualLinkUrl => {
                        self.submit_editorial_manual_post(cx);
                    }
                    ActiveCommunityInput::EditorialEditTitle => {
                        self.state.focus_input(ActiveCommunityInput::EditorialEditBody);
                        cx.notify();
                    }
                    ActiveCommunityInput::EditorialEditBody
                    | ActiveCommunityInput::EditorialEditWhyShown
                    | ActiveCommunityInput::EditorialEditDeadline => {
                        self.save_edit_editorial_post(cx);
                    }
                    ActiveCommunityInput::MomentComposerBody
                    | ActiveCommunityInput::MomentComposerTags => {
                        self.submit_moment_post(cx);
                    }
                    ActiveCommunityInput::MomentCommentInput => {
                        self.submit_moment_comment(cx);
                    }
                    ActiveCommunityInput::MomentProfileBio => {
                        self.save_moment_profile_bio(cx);
                    }
                    ActiveCommunityInput::MomentMusicTitle => {
                        self.state.focus_input(ActiveCommunityInput::MomentMusicArtist);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentMusicArtist => {
                        self.state.focus_input(ActiveCommunityInput::MomentMusicAlbum);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentMusicAlbum => {
                        self.state.focus_input(ActiveCommunityInput::MomentMusicGenre);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentMusicGenre => {
                        self.state.focus_input(ActiveCommunityInput::MomentMusicLyrics);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentMusicLyrics => {
                        self.submit_moments_music_publish(cx);
                    }
                    ActiveCommunityInput::MomentBookTitle => {
                        self.state.focus_input(ActiveCommunityInput::MomentBookAuthor);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentBookAuthor => {
                        self.state.focus_input(ActiveCommunityInput::MomentBookSummary);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentBookSummary => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentBookChapterTitle);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentBookChapterTitle => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentBookChapterContent);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentBookChapterContent => {
                        self.submit_moments_book_publish(cx);
                    }
                    ActiveCommunityInput::MomentShopTitle => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentShopPriceYuan);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentShopPriceYuan => {
                        self.state.focus_input(ActiveCommunityInput::MomentShopStock);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentShopStock => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentShopCategory);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentShopCategory => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentShopCoverUrl);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentShopCoverUrl => {
                        self.state
                            .focus_input(ActiveCommunityInput::MomentShopDescription);
                        cx.notify();
                    }
                    ActiveCommunityInput::MomentShopDescription => {
                        self.submit_moments_shop_editor(cx);
                    }
                    ActiveCommunityInput::None => return false,
                }
                true
            }
            "tab" => {
                let next = match target {
                    ActiveCommunityInput::QuickPostTitle => ActiveCommunityInput::QuickPostBody,
                    ActiveCommunityInput::QuickPostBody => ActiveCommunityInput::QuickPostTitle,
                    ActiveCommunityInput::ComposerTitle => ActiveCommunityInput::ComposerBody,
                    ActiveCommunityInput::ComposerBody => ActiveCommunityInput::ComposerTitle,
                    ActiveCommunityInput::CreateCommSlug => ActiveCommunityInput::CreateCommName,
                    ActiveCommunityInput::CreateCommName => {
                        ActiveCommunityInput::CreateCommDescription
                    }
                    ActiveCommunityInput::CreateCommDescription => {
                        ActiveCommunityInput::CreateCommSlug
                    }
                    ActiveCommunityInput::ProfileEditDisplayName => {
                        ActiveCommunityInput::ProfileEditPronouns
                    }
                    ActiveCommunityInput::ProfileEditPronouns => {
                        ActiveCommunityInput::ProfileEditBio
                    }
                    ActiveCommunityInput::ProfileEditBio => {
                        ActiveCommunityInput::ProfileEditLocation
                    }
                    ActiveCommunityInput::ProfileEditLocation => {
                        ActiveCommunityInput::ProfileEditWebsite
                    }
                    ActiveCommunityInput::ProfileEditWebsite => {
                        ActiveCommunityInput::ProfileEditDisplayName
                    }
                    ActiveCommunityInput::AdvSearchFrom => ActiveCommunityInput::AdvSearchMentions,
                    ActiveCommunityInput::AdvSearchMentions => ActiveCommunityInput::AdvSearchSince,
                    ActiveCommunityInput::AdvSearchSince => ActiveCommunityInput::AdvSearchUntil,
                    ActiveCommunityInput::AdvSearchUntil => ActiveCommunityInput::AdvSearchDomain,
                    ActiveCommunityInput::AdvSearchDomain => ActiveCommunityInput::AdvSearchLang,
                    ActiveCommunityInput::AdvSearchLang => ActiveCommunityInput::AdvSearchFrom,
                    ActiveCommunityInput::CustomFeedServiceDid => {
                        ActiveCommunityInput::CustomFeedRkey
                    }
                    ActiveCommunityInput::CustomFeedRkey => {
                        ActiveCommunityInput::CustomFeedDisplayName
                    }
                    ActiveCommunityInput::CustomFeedDisplayName => {
                        ActiveCommunityInput::CustomFeedDesc
                    }
                    ActiveCommunityInput::CustomFeedDesc => {
                        ActiveCommunityInput::CustomFeedServiceDid
                    }
                    ActiveCommunityInput::StarterPackName => ActiveCommunityInput::StarterPackDesc,
                    ActiveCommunityInput::StarterPackDesc => ActiveCommunityInput::StarterPackName,
                    ActiveCommunityInput::ListEditorName => ActiveCommunityInput::ListEditorDesc,
                    ActiveCommunityInput::ListEditorDesc => ActiveCommunityInput::ListEditorName,
                    ActiveCommunityInput::AutoModRuleName => {
                        ActiveCommunityInput::AutoModRuleKeywords
                    }
                    ActiveCommunityInput::AutoModRuleKeywords => {
                        ActiveCommunityInput::AutoModRuleRegex
                    }
                    ActiveCommunityInput::AutoModRuleRegex => ActiveCommunityInput::AutoModRuleName,
                    ActiveCommunityInput::BotStudioName => ActiveCommunityInput::BotStudioHandle,
                    ActiveCommunityInput::BotStudioHandle => ActiveCommunityInput::BotStudioPersona,
                    ActiveCommunityInput::BotStudioPersona => ActiveCommunityInput::BotStudioName,
                    ActiveCommunityInput::BotStudioEditName => {
                        ActiveCommunityInput::BotStudioEditBio
                    }
                    ActiveCommunityInput::BotStudioEditBio => {
                        ActiveCommunityInput::BotStudioEditPersona
                    }
                    ActiveCommunityInput::BotStudioEditPersona => {
                        ActiveCommunityInput::BotStudioEditName
                    }
                    ActiveCommunityInput::OzoneLabelVal => ActiveCommunityInput::OzoneComment,
                    ActiveCommunityInput::OzoneComment => ActiveCommunityInput::OzoneLabelVal,
                    ActiveCommunityInput::AtprotoNewHandle => {
                        ActiveCommunityInput::AtprotoAppPassName
                    }
                    ActiveCommunityInput::AtprotoAppPassName => {
                        ActiveCommunityInput::AtprotoNewHandle
                    }
                    ActiveCommunityInput::EditorialBrief => {
                        ActiveCommunityInput::EditorialTopicPrompt
                    }
                    ActiveCommunityInput::EditorialTopicPrompt => {
                        ActiveCommunityInput::EditorialBrief
                    }
                    ActiveCommunityInput::EditorialManualTitle => {
                        ActiveCommunityInput::EditorialManualBody
                    }
                    ActiveCommunityInput::EditorialManualBody => {
                        ActiveCommunityInput::EditorialManualLinkUrl
                    }
                    ActiveCommunityInput::EditorialManualLinkUrl => {
                        ActiveCommunityInput::EditorialManualTitle
                    }
                    ActiveCommunityInput::EditorialEditTitle => {
                        ActiveCommunityInput::EditorialEditBody
                    }
                    ActiveCommunityInput::EditorialEditBody => {
                        ActiveCommunityInput::EditorialEditWhyShown
                    }
                    ActiveCommunityInput::EditorialEditWhyShown => {
                        ActiveCommunityInput::EditorialEditDeadline
                    }
                    ActiveCommunityInput::EditorialEditDeadline => {
                        ActiveCommunityInput::EditorialEditTitle
                    }
                    ActiveCommunityInput::MomentComposerBody => {
                        ActiveCommunityInput::MomentComposerTags
                    }
                    ActiveCommunityInput::MomentComposerTags => {
                        ActiveCommunityInput::MomentComposerBody
                    }
                    ActiveCommunityInput::MomentMusicTitle => {
                        ActiveCommunityInput::MomentMusicArtist
                    }
                    ActiveCommunityInput::MomentMusicArtist => {
                        ActiveCommunityInput::MomentMusicAlbum
                    }
                    ActiveCommunityInput::MomentMusicAlbum => {
                        ActiveCommunityInput::MomentMusicGenre
                    }
                    ActiveCommunityInput::MomentMusicGenre => {
                        ActiveCommunityInput::MomentMusicLyrics
                    }
                    ActiveCommunityInput::MomentMusicLyrics => {
                        ActiveCommunityInput::MomentMusicTitle
                    }
                    ActiveCommunityInput::MomentBookTitle => {
                        ActiveCommunityInput::MomentBookAuthor
                    }
                    ActiveCommunityInput::MomentBookAuthor => {
                        ActiveCommunityInput::MomentBookSummary
                    }
                    ActiveCommunityInput::MomentBookSummary => {
                        ActiveCommunityInput::MomentBookChapterTitle
                    }
                    ActiveCommunityInput::MomentBookChapterTitle => {
                        ActiveCommunityInput::MomentBookChapterContent
                    }
                    ActiveCommunityInput::MomentBookChapterContent => {
                        ActiveCommunityInput::MomentBookTitle
                    }
                    ActiveCommunityInput::MomentShopTitle => {
                        ActiveCommunityInput::MomentShopPriceYuan
                    }
                    ActiveCommunityInput::MomentShopPriceYuan => {
                        ActiveCommunityInput::MomentShopStock
                    }
                    ActiveCommunityInput::MomentShopStock => {
                        ActiveCommunityInput::MomentShopCategory
                    }
                    ActiveCommunityInput::MomentShopCategory => {
                        ActiveCommunityInput::MomentShopCoverUrl
                    }
                    ActiveCommunityInput::MomentShopCoverUrl => {
                        ActiveCommunityInput::MomentShopDescription
                    }
                    ActiveCommunityInput::MomentShopDescription => {
                        ActiveCommunityInput::MomentShopTitle
                    }
                    other => other,
                };
                self.state.focus_input(next);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// Returns `true` when any text input inside the minimalist Editorial Feed (`动态`) is focused.
    pub fn has_active_editorial_input(&self) -> bool {
        self.state.active_input.is_editorial_input()
    }

    /// Commits text / CJK IME input into the focused Editorial Feed input (used in both Standalone and DockedSidebar modes).
    pub fn handle_editorial_ime_commit(&mut self, raw_text: &str, cx: &mut Context<Self>) -> bool {
        if !self.has_active_editorial_input() {
            return false;
        }
        self.insert_text_to_active_input(raw_text, cx)
    }

    /// Handles non-character keystrokes (`backspace`, `enter`, `tab`, `space`, `escape`) for the Editorial Feed.
    pub fn handle_editorial_key_down(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.eq_ignore_ascii_case("escape") {
            return self.dismiss_editorial_escape(cx);
        }
        if !self.has_active_editorial_input() {
            return false;
        }
        self.handle_non_char_key_input(key, is_shift, is_alt, cx)
    }

    fn dismiss_editorial_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.moments.close_transient_popovers() {
            cx.notify();
            return true;
        }
        if self.state.moments.editing_bio {
            self.cancel_edit_moment_bio(cx);
            return true;
        }
        if self.state.editorial.open_menu_post_id.take().is_some() {
            cx.notify();
            return true;
        }
        if self.state.editorial.editing_post_id.is_some() {
            self.cancel_edit_editorial_post(cx);
            return true;
        }
        if self.has_active_editorial_input() {
            self.state.blur_input();
            cx.notify();
            return true;
        }
        if self.state.moments.commenting_post_id.is_some() {
            self.cancel_moment_comment(cx);
            return true;
        }
        if self.state.moments.composer_open {
            self.close_moment_composer(cx);
            return true;
        }
        if self.state.moments.music_publish_open {
            self.close_moments_music_publish_form(cx);
            return true;
        }
        if self.state.moments.book_publish_open {
            self.close_moments_book_publish_form(cx);
            return true;
        }
        if self.state.moments.shop_editor.open {
            self.close_moments_shop_editor(cx);
            return true;
        }
        if self.state.editorial.manual_composer_open {
            self.state.editorial.manual_composer_open = false;
            self.state.editorial.manual_error = None;
            cx.notify();
            return true;
        }
        if self.state.editorial.controls_open {
            self.state.editorial.controls_open = false;
            cx.notify();
            return true;
        }
        if matches!(
            self.state.moments.sub_view,
            super::moments_state::MomentsSubView::ProfileAlbum { .. }
        ) {
            self.return_to_moments_feed(cx);
            return true;
        }
        false
    }

    /// Progressive Escape cascade inside Community (strictly matching visual Z-order):
    /// 1) Close topmost open Community popover (Identity Switcher / Algo Tuner / Explain / Award / Quote / Summon Bot)
    /// 2) Dismiss open Composer `@/#`/`c/` autocomplete popup
    /// 3) Close open Community modal sheet (Composer / Create Community / Edit Profile)
    /// 4) Close open inline List Editor / Bookmark Folder Move picker
    /// 5) Dismiss open Editorial Feed menu/editor/input/controls
    /// 6) Blur focused Community text input
    /// 7) Return `false` so `AppShell::dismiss_post_auth_escape` exits Community back to `Chats`.
    pub fn handle_escape_key(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.active_popover.is_some() {
            self.state.active_popover = None;
            if matches!(
                self.state.active_input,
                ActiveCommunityInput::QuotePostNote | ActiveCommunityInput::DetailSummonPrompt
            ) {
                self.state.blur_input();
            }
            cx.notify();
            return true;
        }
        if self.state.active_modal == Some(CommunityModal::Composer)
            && compute_composer_autocomplete(self).is_some()
        {
            self.state.composer.autocomplete_dismissed = true;
            cx.notify();
            return true;
        }
        if self.state.active_modal == Some(CommunityModal::Composer)
            && (self.state.composer.bsky.show_threadgate_sheet
                || self.state.composer.bsky.show_labels_sheet)
        {
            self.state.composer.bsky.show_threadgate_sheet = false;
            self.state.composer.bsky.show_labels_sheet = false;
            cx.notify();
            return true;
        }
        if let Some(modal) = self.state.active_modal.take() {
            match modal {
                CommunityModal::Composer => {
                    if self.state.active_input.is_composer_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::CreateCommunity => {
                    if self.state.active_input.is_create_comm_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::EditProfile => {
                    if self.state.active_input.is_profile_edit_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::AdvancedSearch => {
                    if self.state.active_input.is_advanced_search_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::CustomFeedRegister => {
                    if self.state.active_input.is_custom_feed_register_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::StarterPackWizard => {
                    if self.state.active_input.is_starter_pack_wizard_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::ReportDialog => {
                    if self.state.active_input.is_report_dialog_input() {
                        self.state.blur_input();
                    }
                }
                CommunityModal::CantSubscribePrompt => {}
            }
            cx.notify();
            return true;
        }
        if self.state.list_editor_open {
            self.close_list_editor(cx);
            return true;
        }
        if self.state.bookmark_moving_post_id.is_some() {
            self.state.bookmark_moving_post_id = None;
            cx.notify();
            return true;
        }
        if !self.state.editorial.legacy_community_mode && self.dismiss_editorial_escape(cx) {
            return true;
        }
        if self.state.active_input != ActiveCommunityInput::None {
            self.state.blur_input();
            cx.notify();
            return true;
        }
        if !self.state.route_stack.is_empty() || self.state.route != CommunityRoute::Feed {
            self.go_back(cx);
            return true;
        }
        false
    }
}

impl CommunityWorkspace {
    // -------------------------------------------------------------------------
    // Navigation & Feed Controls
    // -------------------------------------------------------------------------

    pub fn navigate_to(&mut self, route: CommunityRoute, cx: &mut Context<Self>) {
        self.state.blur_input();
        self.state.push_route(route.clone());
        self.load_data_for_route(&route, cx);
        cx.notify();
    }

    pub fn replace_route(&mut self, route: CommunityRoute, cx: &mut Context<Self>) {
        self.state.blur_input();
        self.state.replace_route(route.clone());
        self.load_data_for_route(&route, cx);
        cx.notify();
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        self.state.blur_input();
        if self.state.go_back() {
            let cur = self.state.route.clone();
            self.load_data_for_route(&cur, cx);
        }
        cx.notify();
    }

    fn load_data_for_route(&mut self, route: &CommunityRoute, cx: &mut Context<Self>) {
        match route {
            CommunityRoute::Feed => {
                if self.state.feed_items.is_empty() {
                    self.load_feed(cx);
                }
            }
            CommunityRoute::PostDetail(pid) => self.load_post_detail(pid.clone(), cx),
            CommunityRoute::CommunityPage(slug) => self.load_community_page(slug.clone(), cx),
            CommunityRoute::ActorProfile(handle) => self.load_actor_profile(handle.clone(), cx),
            CommunityRoute::Explore { initial_query } => {
                let q = initial_query.clone().unwrap_or_default();
                self.state.explore_search_draft = q.clone();
                self.state.explore_show_discovery = q.trim().is_empty();
                self.execute_search(q, self.state.search_tab, cx);
            }
            CommunityRoute::Notifications => self.load_notifications(cx),
            CommunityRoute::BookmarksLists => self.load_saved_posts(cx),
            CommunityRoute::ModQueue(slug) => {
                if matches!(
                    self.state.mod_tab,
                    ModConsoleTab::UserModeration | ModConsoleTab::OzoneQueue
                ) {
                    self.state.mod_tab = ModConsoleTab::Queue;
                }
                let target = slug
                    .clone()
                    .or_else(|| self.moderated_communities().first().map(|c| c.slug.clone()));
                if let Some(s) = target {
                    self.load_mod_queue(s, cx);
                } else {
                    self.state.mod_slug = None;
                    self.state.mod_community = None;
                    self.state.mod_queue.clear();
                    self.state.mod_logs.clear();
                }
            }
            CommunityRoute::BotStudio => {
                self.state.bsky_bot_studio_tab = BotStudioPanelTab::AiBotStudio;
                self.ensure_bot_studio_selected_hydrated(cx);
            }
            CommunityRoute::AtprotoSettings => {
                self.state.bsky_bot_studio_tab = BotStudioPanelTab::AtprotoAccountPds;
                self.sync_atproto_account_from_session();
            }
            CommunityRoute::FeedsDirectory => {
                self.state.bookmarks_section = BookmarksListsSection::FeedsDirectory;
                self.load_bsky_feeds_directory(cx);
            }
            CommunityRoute::SavedFeeds => {
                self.state.bookmarks_section = BookmarksListsSection::SavedFeeds;
                self.load_bsky_feeds_directory(cx);
            }
            CommunityRoute::Lists => {
                self.state.bookmarks_section = BookmarksListsSection::Lists;
                self.load_saved_posts(cx);
            }
            CommunityRoute::StarterPack(_) => {
                if self.state.feed_items.is_empty() {
                    self.load_feed(cx);
                }
            }
            CommunityRoute::Bookmarks => {
                self.state.bookmarks_section = BookmarksListsSection::Bookmarks;
                self.load_saved_posts(cx);
            }
            CommunityRoute::ModerationSettings => {
                self.state.mod_tab = ModConsoleTab::UserModeration;
            }
            CommunityRoute::OzoneConsole => {
                self.state.mod_tab = ModConsoleTab::OzoneQueue;
                let target = self.moderated_communities().first().map(|c| c.slug.clone());
                if let Some(s) = target {
                    self.load_mod_queue(s, cx);
                }
            }
            CommunityRoute::CustomFeed { uri, .. } => {
                self.state.bsky_selected_feed_uri = uri.clone();
                self.load_feed(cx);
            }
            CommunityRoute::Hashtag(tag) => {
                let q = format!("#{}", tag.trim_start_matches('#'));
                self.state.explore_search_draft = q.clone();
                self.state.explore_show_discovery = false;
                self.execute_search(q, self.state.search_tab, cx);
            }
        }
    }

    pub fn toggle_popover(&mut self, pop: CommunityPopover, cx: &mut Context<Self>) {
        if self.state.active_popover.as_ref() == Some(&pop) {
            self.state.active_popover = None;
        } else {
            self.state.active_popover = Some(pop);
        }
        if !matches!(
            self.state.active_popover,
            Some(CommunityPopover::QuotePost(_))
        ) && self.state.active_input == ActiveCommunityInput::QuotePostNote
        {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn open_quick_post_composer(&mut self, cx: &mut Context<Self>) {
        if self.state.route != CommunityRoute::Feed {
            self.state.replace_route(CommunityRoute::Feed);
        }
        self.state.active_popover = None;
        self.state.quick_post_expanded = true;
        self.state.quick_post_validation_error = None;
        self.state.focus_input(ActiveCommunityInput::QuickPostBody);
        cx.notify();
    }

    pub fn open_post_detail(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.mirror_community_post_signal(
            &post_id,
            UserContentSignalKind::Click,
            None,
            None,
        );
        self.navigate_to(CommunityRoute::PostDetail(post_id), cx);
    }

    pub fn open_actor_profile(&mut self, handle_or_id: String, cx: &mut Context<Self>) {
        self.navigate_to(CommunityRoute::ActorProfile(handle_or_id), cx);
    }

    pub fn open_explore_with_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.navigate_to(
            CommunityRoute::Explore {
                initial_query: Some(query),
            },
            cx,
        );
    }

    pub fn select_feed_tab(&mut self, tab: FeedTab, cx: &mut Context<Self>) {
        self.state.active_tab = tab;
        if self.state.route != CommunityRoute::Feed {
            self.state.replace_route(CommunityRoute::Feed);
        }
        self.load_feed(cx);
    }

    pub fn set_actor_filter(&mut self, filter: ActorFilter, cx: &mut Context<Self>) {
        if self.state.actor_filter != filter {
            self.state.actor_filter = filter;
            self.load_feed(cx);
        }
    }

    pub fn set_feed_sort(&mut self, sort: FeedSort, cx: &mut Context<Self>) {
        if self.state.sort != sort {
            self.state.sort = sort;
            self.load_feed(cx);
        }
    }

    pub fn set_time_window(&mut self, tw: TimeWindow, cx: &mut Context<Self>) {
        if self.state.time_window != tw {
            self.state.time_window = tw;
            self.load_feed(cx);
        }
    }

    pub fn cycle_density(&mut self, cx: &mut Context<Self>) {
        self.state.density = match self.state.density {
            FeedDensity::Card => FeedDensity::Compact,
            FeedDensity::Compact => FeedDensity::Classic,
            FeedDensity::Classic => FeedDensity::Card,
        };
        cx.notify();
    }

    pub fn refresh_feed_from_ws_banner(&mut self, cx: &mut Context<Self>) {
        self.state.trigger_bsky_soft_reset();
        self.feed_scroll_handle.set_offset(point(px(0.0), px(0.0)));
        self.load_feed(cx);
    }

    /// Resolves the active `@bsky.app/alf@0.2.2` palette (`Light`, `Dim` default dark, `Dark`).
    pub fn bsky_palette(&self) -> BlueskyPalette {
        BlueskyPalette::resolve(&self.palette, self.state.bsky_theme, self.state.bsky_font_scale)
    }

    pub fn set_bsky_theme_variant(
        &mut self,
        variant: BlueskyThemeVariant,
        cx: &mut Context<Self>,
    ) {
        self.state.bsky_theme = variant;
        cx.notify();
    }

    /// Cycles Bluesky appearance mode (`Light -> Dim -> Dark -> Light`).
    pub fn cycle_bsky_theme(&mut self, cx: &mut Context<Self>) {
        let next = match self.bsky_palette().mode {
            BlueskyThemeMode::Light => BlueskyThemeVariant::Dim,
            BlueskyThemeMode::Dim => BlueskyThemeVariant::Dark,
            BlueskyThemeMode::Dark => BlueskyThemeVariant::Light,
        };
        self.set_bsky_theme_variant(next, cx);
    }

    pub fn set_bsky_font_scale(&mut self, scale: BlueskyFontScale, cx: &mut Context<Self>) {
        self.state.bsky_font_scale = scale;
        cx.notify();
    }

    /// Selects a pinned Bluesky Home feed tab (Following, Discover, custom feed, or AI-Bot feed).
    pub fn select_bsky_pinned_feed(&mut self, feed_uri: String, cx: &mut Context<Self>) {
        self.state.bsky_selected_feed_uri = feed_uri.clone();
        self.state.bsky_feed_shutdown_msg = None;
        if let Some(feed) = self
            .state
            .bsky_pinned_feeds
            .iter_mut()
            .find(|f| f.uri == feed_uri)
        {
            feed.unread_dot = false;
            if feed.is_retired {
                self.state.bsky_feed_shutdown_msg = Some(
                    "This feed generator is no longer active or has been retired.".to_string(),
                );
            }
        }
        let target_tab = if feed_uri == "following" {
            FeedTab::Following
        } else {
            FeedTab::ForYou
        };
        self.state.active_tab = target_tab;
        if self.state.route != CommunityRoute::Feed {
            self.state.replace_route(CommunityRoute::Feed);
        }
        self.load_feed(cx);
        self.load_bsky_timeline_overlay(cx);
    }

    /// Bluesky Home soft-reset: scrolls back to top, clears unread dots/banners, and refreshes feed.
    pub fn soft_reset_active_feed(&mut self, cx: &mut Context<Self>) {
        self.state.trigger_bsky_soft_reset();
        self.feed_scroll_handle.set_offset(point(px(0.0), px(0.0)));
        self.load_feed(cx);
    }

    /// Restores recommended Bluesky feeds (`["Following", "Discover"]`) from `NoSavedFeedsOfAnyType`.
    pub fn restore_recommended_bsky_feeds(&mut self, cx: &mut Context<Self>) -> Vec<String> {
        let restored = self.state.restore_recommended_bsky_feeds();
        self.load_feed(cx);
        cx.notify();
        restored
    }

    /// Hydrates per-post ATProto overlays (AT-URI, CID, labels, threadgate/postgate, quote/save counts)
    /// from `CommunityClientFacade::bsky_get_timeline` without disturbing legacy feed items.
    pub fn load_bsky_timeline_overlay(&mut self, cx: &mut Context<Self>) {
        let my_gen = self.state.feed_gen;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.bsky_get_timeline(None, Some(25), None).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.feed_gen != my_gen {
                    return;
                }
                if let Ok(Ok(timeline)) = res {
                    for fv in timeline.feed {
                        let uri_str = fv.post.uri.to_string();
                        let ov = this.state.bsky_post_overlay_mut(&uri_str);
                        ov.at_uri = uri_str;
                        ov.cid = fv.post.cid.to_string();
                        ov.author_did = fv.post.author.did.to_string();
                        ov.author_is_invalid_handle =
                            fv.post.author.handle.as_str().eq_ignore_ascii_case("handle.invalid");
                        ov.quotes_count = fv.post.quote_count.unwrap_or(0);
                        ov.saves_count = fv.post.bookmark_count.unwrap_or(0);
                        if let Some(viewer) = &fv.post.viewer {
                            ov.threadgate.reply_disabled_for_viewer =
                                viewer.reply_disabled.unwrap_or(false);
                            ov.postgate.embedding_disabled =
                                viewer.embedding_disabled.unwrap_or(false);
                            ov.is_pinned = viewer.pinned.unwrap_or(false);
                        }
                        if let Some(labels) = fv.post.labels {
                            ov.labels = labels
                                .into_iter()
                                .map(|l| {
                                    let no_ov = l.val.eq_ignore_ascii_case("!hide")
                                        || l.val.eq_ignore_ascii_case("!takedown")
                                        || l.val.eq_ignore_ascii_case("!suspend");
                                    BskyPostLabel {
                                        val: l.val,
                                        src_did: l.src.to_string(),
                                        labeler_name: "ATProto Labeler".to_string(),
                                        no_override: no_ov,
                                        is_self_label: false,
                                    }
                                })
                                .collect();
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn load_feed(&mut self, cx: &mut Context<Self>) {
        self.state.feed_gen = self.state.feed_gen.wrapping_add(1);
        let my_gen = self.state.feed_gen;
        self.state.feed_loading = true;
        self.state.feed_loading_more = false;
        self.state.feed_error = None;
        let req = FeedRequestDto {
            tab: self.state.active_tab.clone(),
            sort: self.state.sort,
            time_window: self.state.time_window,
            actor_filter: self.state.actor_filter,
            flair: self.state.active_flair.clone(),
            cursor: None,
            limit: 25,
            algo_override: Some(self.state.algo_prefs.clone()),
            now_ms: None,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let r = facade.get_feed(&req).await;
                let mode = facade.runtime_mode();
                (r, mode)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.feed_gen != my_gen {
                    return;
                }
                this.state.feed_loading = false;
                match res {
                    Ok((Ok(mut resp), mode)) => {
                        this.state.runtime_mode = mode;
                        this.state.overlay_in_flight_feed_items(&mut resp.items);
                        this.state.feed_items = resp.items;
                        this.state.next_cursor = resp.next_cursor;
                        this.state.feed_error = None;
                    }
                    Ok((Err(e), mode)) => {
                        this.state.runtime_mode = mode;
                        this.state.feed_error = Some(e.to_string());
                    }
                    Err(e) => {
                        this.state.feed_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_feed(&mut self, cx: &mut Context<Self>) {
        if self.state.feed_loading || self.state.feed_loading_more {
            return;
        }
        let Some(cursor) = self.state.next_cursor.clone() else {
            return;
        };
        let my_gen = self.state.feed_gen;
        self.state.feed_loading_more = true;
        let req = FeedRequestDto {
            tab: self.state.active_tab.clone(),
            sort: self.state.sort,
            time_window: self.state.time_window,
            actor_filter: self.state.actor_filter,
            flair: self.state.active_flair.clone(),
            cursor: Some(cursor),
            limit: 25,
            algo_override: Some(self.state.algo_prefs.clone()),
            now_ms: None,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move { facade.get_feed(&req).await })
                .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.feed_gen != my_gen {
                    return;
                }
                this.state.feed_loading_more = false;
                if let Ok(Ok(mut resp)) = res {
                    this.state.overlay_in_flight_feed_items(&mut resp.items);
                    for it in resp.items {
                        if !this
                            .state
                            .feed_items
                            .iter()
                            .any(|x| x.post.post_id == it.post.post_id)
                        {
                            this.state.feed_items.push(it);
                        }
                    }
                    this.state.advance_bsky_feed_cursor(resp.next_cursor);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    // -------------------------------------------------------------------------
    // Algo Prefs, Quick-Post & Post Interactions
    // -------------------------------------------------------------------------

    pub fn save_algo_prefs(&mut self, cx: &mut Context<Self>) {
        let sanitized = sanitize_algo_prefs(&self.state.algo_draft);
        self.state.algo_draft = sanitized.clone();
        self.state.algo_prefs = sanitized.clone();
        self.state.active_popover = None;
        self.state.algo_prefs_gen = self.state.algo_prefs_gen.wrapping_add(1);
        let my_algo_gen = self.state.algo_prefs_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        self.load_feed(cx);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_algo_prefs(&sanitized).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.algo_prefs_gen != my_algo_gen
                    || this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(saved)) => {
                        let clean = sanitize_algo_prefs(&saved);
                        this.state.algo_prefs = clean.clone();
                        this.state.algo_draft = clean;
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "算法偏好已更新", "Algorithm preferences saved")
                                    .to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn submit_quick_post(&mut self, cx: &mut Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可发布社区动态",
            "Sign in to publish a post",
            cx,
        ) {
            return;
        }
        if self.state.quick_post_submitting {
            return;
        }
        let body = self.state.quick_post_body.trim().to_string();
        let title = {
            let t = self.state.quick_post_title.trim().to_string();
            if t.is_empty() { None } else { Some(t) }
        };
        if body.is_empty() && title.is_none() {
            let lang = self.language_id.as_str();
            self.state.quick_post_validation_error = Some(
                tr_str(lang, "请输入帖子正文或标题后再发布", "Post content cannot be empty")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.state.quick_post_validation_error = None;
        self.state.quick_post_submitting = true;
        let req = CreatePostRequest {
            community_slug: self.state.quick_post_community.clone(),
            format: if title.is_some() {
                PostFormat::Article
            } else {
                PostFormat::Micro
            },
            title,
            body,
            status: PostStatus::Published,
            ..Default::default()
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res =
                run_on_community_tokio(&handle, async move { facade.create_post(&req).await }).await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(created)) = res {
                        this.reload_routes_after_cross_actor_published_post(&created.post, cx);
                    }
                    return;
                }
                this.state.quick_post_submitting = false;
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(created)) => {
                        this.state.quick_post_title.clear();
                        this.state.quick_post_body.clear();
                        this.state.quick_post_expanded = false;
                        this.state.blur_input();
                        this.state.feed_items.insert(
                            0,
                            FeedItemDto {
                                post: created.post,
                                explanation: None,
                                rank_score: 100.0,
                                is_exploration_slot: false,
                            },
                        );
                        if this.state.feed_loading || this.state.feed_loading_more {
                            this.load_feed(cx);
                        }
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "帖子已发布", "Post published").to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        this.state.quick_post_validation_error = Some(e.to_string());
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(e) => {
                        this.state.quick_post_validation_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_detail_if_loading_post(
        &mut self,
        _post_id: &str,
        allow_saved_reload: bool,
        cx: &mut Context<Self>,
    ) {
        if self.state.feed_loading || self.state.feed_loading_more {
            self.load_feed(cx);
        }
        match self.state.route.clone() {
            CommunityRoute::PostDetail(id) => {
                if self.state.detail_loading {
                    self.load_post_detail(id, cx);
                }
            }
            CommunityRoute::CommunityPage(slug) => {
                if self.state.community_loading || self.state.community_loading_more {
                    self.load_community_page(slug, cx);
                }
            }
            CommunityRoute::ActorProfile(handle) => {
                if self.state.profile_loading {
                    self.load_actor_profile(handle, cx);
                }
            }
            CommunityRoute::Explore { .. } => {
                if self.state.search_loading {
                    let q = self.state.explore_search_draft.trim().to_string();
                    self.execute_search(q, self.state.search_tab, cx);
                }
            }
            CommunityRoute::BookmarksLists => {
                // CRITICAL: Pass `allow_saved_reload = false` ONLY from `flush_bookmark_sync` so
                // F2/F3 Order 2 `bookmark_recent_overrides` and `R8-7B` stay untouched; non-bookmark
                // post mutations pass `true` to prevent Case B wipes on the Saved tab.
                if allow_saved_reload && self.state.saved_loading {
                    self.load_saved_posts(cx);
                }
                if self.state.list_feed_loading {
                    if let Some(lid) = self.state.selected_list_id.clone() {
                        self.load_selected_list_feed(lid, cx);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn reload_routes_after_cross_actor_published_post(
        &mut self,
        post: &CommunityPostDto,
        cx: &mut Context<Self>,
    ) {
        if post.status != PostStatus::Published || post.is_removed {
            self.reload_detail_if_loading_post(&post.post_id, true, cx);
            cx.notify();
            return;
        }
        // Always refresh active actor's Feed (and matching CommunityPage / ActorProfile) cleanly
        // via GET instead of injecting the submitter's DTO with submitter's viewer_vote/liked flags.
        let was_feed_loading = self.state.feed_loading || self.state.feed_loading_more;
        let was_comm_loading = self.state.community_loading || self.state.community_loading_more;
        let was_profile_loading = self.state.profile_loading;
        let on_matching_comm = post.community_slug.as_deref().is_some_and(|slug| {
            matches!(
                &self.state.route,
                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(slug)
            )
        });
        let on_matching_author = matches!(
            &self.state.route,
            CommunityRoute::ActorProfile(h) if h.eq_ignore_ascii_case(&post.author_handle)
        );
        self.reload_detail_if_loading_post(&post.post_id, true, cx);
        if !was_feed_loading {
            self.load_feed(cx);
        }
        if on_matching_comm && !was_comm_loading {
            if let CommunityRoute::CommunityPage(slug) = self.state.route.clone() {
                self.load_community_page(slug, cx);
            }
        }
        if on_matching_author && !was_profile_loading {
            if let CommunityRoute::ActorProfile(h) = self.state.route.clone() {
                self.load_actor_profile(h, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn reload_comment_route_if_loading(
        &mut self,
        _detail_pid: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.state.feed_loading || self.state.feed_loading_more {
            self.load_feed(cx);
        }
        match self.state.route.clone() {
            CommunityRoute::PostDetail(id) => {
                if self.state.detail_loading {
                    self.load_post_detail(id, cx);
                }
            }
            CommunityRoute::CommunityPage(slug) => {
                if self.state.community_loading || self.state.community_loading_more {
                    self.load_community_page(slug, cx);
                }
            }
            CommunityRoute::ActorProfile(handle) => {
                if self.state.profile_loading {
                    self.load_actor_profile(handle, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn reload_recommended_actors(&mut self, cx: &mut Context<Self>) {
        self.state.recommended_actors_gen = self.state.recommended_actors_gen.wrapping_add(1);
        self.state.recommended_actors_loading = true;
        let my_rec_gen = self.state.recommended_actors_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let facade = self.facade.clone();
        let rt_handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&rt_handle, async move {
                let bots = facade
                    .search(&CommunitySearchRequestDto {
                        query: String::new(),
                        tab: CommunitySearchTab::Bots,
                        limit: 8,
                        ..Default::default()
                    })
                    .await
                    .ok();
                let people = facade
                    .search(&CommunitySearchRequestDto {
                        query: String::new(),
                        tab: CommunitySearchTab::People,
                        limit: 8,
                        ..Default::default()
                    })
                    .await
                    .ok();
                (bots, people)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.recommended_actors_gen != my_rec_gen
                    || this.state.actor_switch_gen != my_actor_gen
                {
                    return;
                }
                this.state.recommended_actors_loading = false;
                if let Ok((bots, people)) = res {
                    let mut rec = Vec::new();
                    if let Some(b) = bots {
                        rec.extend(b.actors);
                    }
                    if let Some(p) = people {
                        for a in p.actors {
                            if !rec.iter().any(|x| x.actor_id == a.actor_id) {
                                rec.push(a);
                            }
                        }
                    }
                    if !rec.is_empty() {
                        for a in &mut rec {
                            this.state.overlay_in_flight_actor_mutations(a);
                        }
                        this.state.recommended_actors = rec;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_actor_route_if_loading(&mut self, cx: &mut Context<Self>) {
        if self.state.recommended_actors_loading {
            self.reload_recommended_actors(cx);
        }
        match self.state.route.clone() {
            CommunityRoute::ActorProfile(handle) => {
                if self.state.profile_loading {
                    self.load_actor_profile(handle, cx);
                }
            }
            CommunityRoute::CommunityPage(slug) => {
                if self.state.community_loading {
                    self.load_community_page(slug, cx);
                }
            }
            CommunityRoute::Explore { .. } => {
                if self.state.search_loading {
                    let q = self.state.explore_search_draft.trim().to_string();
                    self.execute_search(q, self.state.search_tab, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn reload_communities_list(&mut self, cx: &mut Context<Self>) {
        self.state.communities_gen = self.state.communities_gen.wrapping_add(1);
        self.state.communities_loading = true;
        let my_comm_gen = self.state.communities_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let facade = self.facade.clone();
        let rt_handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&rt_handle, async move {
                facade.list_communities(None, Some(50)).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.communities_gen != my_comm_gen
                    || this.state.actor_switch_gen != my_actor_gen
                {
                    return;
                }
                this.state.communities_loading = false;
                if let Ok(Ok(mut c)) = res {
                    for comm in &mut c.communities {
                        this.state.overlay_in_flight_community_mutations(comm);
                    }
                    this.state.communities = c.communities;
                    if matches!(this.state.route, CommunityRoute::ModQueue(None)) {
                        if let Some(s) = this
                            .moderated_communities()
                            .first()
                            .map(|cm| cm.slug.clone())
                        {
                            this.load_mod_queue(s, cx);
                        } else {
                            this.state.mod_slug = None;
                            this.state.mod_community = None;
                            this.state.mod_queue.clear();
                            this.state.mod_logs.clear();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_community_join_route_if_loading(
        &mut self,
        slug: &str,
        cx: &mut Context<Self>,
    ) {
        if self.state.communities_loading {
            self.reload_communities_list(cx);
        }
        if self.state.community_loading
            && matches!(
                &self.state.route,
                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(slug)
            )
        {
            self.load_community_page(slug.to_string(), cx);
        }
        if self.state.mod_loading
            && self
                .state
                .mod_slug
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(slug))
        {
            self.load_mod_queue(slug.to_string(), cx);
        }
        if self.state.search_loading && matches!(self.state.route, CommunityRoute::Explore { .. }) {
            let q = self.state.explore_search_draft.trim().to_string();
            self.execute_search(q, self.state.search_tab, cx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn reconcile_mod_action_caches_and_routes(
        &mut self,
        slug: &str,
        action: ModActionKind,
        target_kind: &str,
        target_id: &str,
        flair: Option<&str>,
        queue_item_id: Option<&str>,
        force_reload_matching_mod_queue: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.apply_mod_action_to_caches(
            slug,
            action,
            target_kind,
            target_id,
            flair,
            queue_item_id,
        );
        if target_kind.eq_ignore_ascii_case("post") {
            let on_target_detail = matches!(
                &self.state.route,
                CommunityRoute::PostDetail(id) if id == target_id
            );
            let on_pin_comm = matches!(action, ModActionKind::Pin | ModActionKind::Unpin)
                && matches!(
                    &self.state.route,
                    CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(slug)
                );
            if on_target_detail {
                if self.state.feed_loading || self.state.feed_loading_more {
                    self.load_feed(cx);
                }
                self.load_post_detail(target_id.to_string(), cx);
            } else if on_pin_comm {
                if self.state.feed_loading || self.state.feed_loading_more {
                    self.load_feed(cx);
                }
                self.load_community_page(slug.to_string(), cx);
            } else {
                self.reload_detail_if_loading_post(target_id, true, cx);
            }
        } else if target_kind.eq_ignore_ascii_case("comment") {
            if let CommunityRoute::PostDetail(id) = self.state.route.clone() {
                if self.state.feed_loading || self.state.feed_loading_more {
                    self.load_feed(cx);
                }
                self.load_post_detail(id, cx);
            } else {
                self.reload_comment_route_if_loading(None, cx);
            }
        }
        let matching_mod_slug = self
            .state
            .mod_slug
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(slug));
        let on_mod_queue = matches!(self.state.route, CommunityRoute::ModQueue(_));
        if matching_mod_slug
            && (force_reload_matching_mod_queue || self.state.mod_loading || on_mod_queue)
        {
            self.load_mod_queue(slug.to_string(), cx);
        }
        cx.notify();
    }

    pub fn vote_post(&mut self, post_id: String, clicked_dir: i8, cx: &mut Context<Self>) {
        let (next_dir, snap) = self.state.apply_optimistic_vote(&post_id, clicked_dir);
        if !self.state.post_vote_last_synced.contains_key(&post_id) {
            if let Some(orig) = snap {
                self.state
                    .post_vote_last_synced
                    .insert(post_id.clone(), orig);
            }
        }
        self.state
            .post_vote_pending_dir
            .insert(post_id.clone(), next_dir);
        cx.notify();
        if self.state.post_vote_in_flight.contains_key(&post_id) {
            self.state.post_vote_dirty.insert(post_id);
            return;
        }
        self.flush_post_vote_sync(post_id, cx);
    }

    fn flush_post_vote_sync(&mut self, post_id: String, cx: &mut Context<Self>) {
        let Some(target_dir) = self.state.post_vote_pending_dir.get(&post_id).copied() else {
            self.state.post_vote_dirty.remove(&post_id);
            self.state.post_vote_last_synced.remove(&post_id);
            return;
        };
        self.state.post_vote_dirty.remove(&post_id);
        self.state.post_vote_flight_seq = self.state.post_vote_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.post_vote_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .post_vote_in_flight
            .insert(post_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(
                    facade
                        .vote_post(&pid, &VoteRequest { direction: target_dir })
                        .await,
                )
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    return;
                }
                if this.state.post_vote_in_flight.get(&post_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.post_vote_in_flight.remove(&post_id);
                match res {
                    Ok(Ok(resp)) => {
                        this.state.post_vote_last_synced.insert(
                            post_id.clone(),
                            (resp.direction, resp.upvotes, resp.downvotes, resp.score),
                        );
                        let is_dirty = this.state.post_vote_dirty.remove(&post_id);
                        if is_dirty
                            && this
                                .state
                                .post_vote_pending_dir
                                .get(&post_id)
                                .copied()
                                .is_some_and(|want| want != target_dir)
                        {
                            this.flush_post_vote_sync(post_id, cx);
                            return;
                        }
                        this.state.post_vote_pending_dir.remove(&post_id);
                        this.state.post_vote_last_synced.remove(&post_id);
                        this.state.reconcile_vote(&resp);
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.state.post_vote_dirty.remove(&post_id);
                        this.state.post_vote_pending_dir.remove(&post_id);
                        if let Some(snap) = this.state.post_vote_last_synced.remove(&post_id) {
                            this.state.rollback_vote(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.post_vote_dirty.remove(&post_id);
                        this.state.post_vote_pending_dir.remove(&post_id);
                        if let Some(snap) = this.state.post_vote_last_synced.remove(&post_id) {
                            this.state.rollback_vote(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_like(&mut self, post_id: String, cx: &mut Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可点赞互动",
            "Sign in to like posts",
            cx,
        ) {
            return;
        }
        let baseline_liked = self
            .state
            .post_like_pending_liked
            .get(&post_id)
            .copied()
            .or_else(|| self.state.find_post(&post_id).map(|p| p.viewer_liked))
            .unwrap_or(false);
        let next_liked = !baseline_liked;
        if !self.state.post_like_last_synced.contains_key(&post_id) {
            if let Some(p) = self.state.find_post(&post_id) {
                self.state
                    .post_like_last_synced
                    .insert(post_id.clone(), (p.viewer_liked, p.likes_count));
            }
        }
        self.state
            .post_like_pending_liked
            .insert(post_id.clone(), next_liked);
        let _ = self.state.apply_optimistic_like_target(&post_id, next_liked);
        self.mirror_community_post_signal(
            &post_id,
            if next_liked {
                UserContentSignalKind::Like
            } else {
                UserContentSignalKind::Unlike
            },
            None,
            None,
        );
        cx.notify();
        if self.state.post_like_in_flight.contains_key(&post_id) {
            if !self.state.post_like_pending_toggle.remove(&post_id) {
                self.state.post_like_pending_toggle.insert(post_id);
            }
            return;
        }
        self.flush_post_like_sync(post_id, cx);
    }

    fn flush_post_like_sync(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.post_like_flight_seq = self.state.post_like_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.post_like_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .post_like_in_flight
            .insert(post_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(facade.toggle_post_like(&pid).await)
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    return;
                }
                if this.state.post_like_in_flight.get(&post_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.post_like_in_flight.remove(&post_id);
                match res {
                    Ok(Ok(resp)) => {
                        this.state
                            .post_like_last_synced
                            .insert(post_id.clone(), (resp.active, resp.count));
                        if this.state.post_like_pending_toggle.remove(&post_id) {
                            this.flush_post_like_sync(post_id, cx);
                            return;
                        }
                        this.state.post_like_pending_liked.remove(&post_id);
                        this.state.post_like_last_synced.remove(&post_id);
                        this.state.reconcile_like(&resp);
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.state.post_like_pending_toggle.remove(&post_id);
                        this.state.post_like_pending_liked.remove(&post_id);
                        if let Some(snap) = this.state.post_like_last_synced.remove(&post_id) {
                            this.state.rollback_like(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.post_like_pending_toggle.remove(&post_id);
                        this.state.post_like_pending_liked.remove(&post_id);
                        if let Some(snap) = this.state.post_like_last_synced.remove(&post_id) {
                            this.state.rollback_like(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn repost_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        let baseline_reposted = self
            .state
            .post_repost_pending_target
            .get(&post_id)
            .copied()
            .or_else(|| self.state.find_post(&post_id).map(|p| p.viewer_reposted))
            .unwrap_or(false);
        let next_reposted = !baseline_reposted;
        if !self.state.post_repost_last_synced.contains_key(&post_id) {
            if let Some(p) = self.state.find_post(&post_id) {
                self.state
                    .post_repost_last_synced
                    .insert(post_id.clone(), (p.viewer_reposted, p.reposts_count));
            }
        }
        self.state
            .post_repost_pending_target
            .insert(post_id.clone(), next_reposted);
        let _ = self
            .state
            .apply_optimistic_repost_target(&post_id, next_reposted);
        cx.notify();
        if self.state.post_repost_in_flight.contains_key(&post_id) {
            if !self.state.post_repost_pending_toggle.remove(&post_id) {
                self.state.post_repost_pending_toggle.insert(post_id);
            }
            return;
        }
        self.flush_post_repost_sync(post_id, cx);
    }

    fn flush_post_repost_sync(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.post_repost_flight_seq = self.state.post_repost_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.post_repost_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .post_repost_in_flight
            .insert(post_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(facade.repost(&pid, &RepostRequest::default()).await)
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    return;
                }
                if this.state.post_repost_in_flight.get(&post_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.post_repost_in_flight.remove(&post_id);
                match res {
                    Ok(Ok(resp)) => {
                        this.state
                            .post_repost_last_synced
                            .insert(post_id.clone(), (resp.reposted, resp.reposts_count));
                        if this.state.post_repost_pending_toggle.remove(&post_id) {
                            this.flush_post_repost_sync(post_id, cx);
                            return;
                        }
                        this.state.post_repost_pending_target.remove(&post_id);
                        this.state.post_repost_last_synced.remove(&post_id);
                        this.state.reconcile_repost(&resp);
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.state.post_repost_pending_toggle.remove(&post_id);
                        this.state.post_repost_pending_target.remove(&post_id);
                        if let Some(snap) = this.state.post_repost_last_synced.remove(&post_id) {
                            this.state.rollback_repost(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.post_repost_pending_toggle.remove(&post_id);
                        this.state.post_repost_pending_target.remove(&post_id);
                        if let Some(snap) = this.state.post_repost_last_synced.remove(&post_id) {
                            this.state.rollback_repost(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_quote_post(&mut self, quoted_post_id: String, cx: &mut Context<Self>) {
        let note = self.state.quote_post_draft.trim().to_string();
        if note.is_empty() {
            return;
        }
        self.state.active_popover = None;
        self.state.quote_post_draft.clear();
        self.state.blur_input();
        let quoted_pid = quoted_post_id.clone();
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let req = CreatePostRequest {
            format: PostFormat::Quote,
            body: note,
            quoted_post_id: Some(quoted_post_id),
            status: PostStatus::Published,
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res =
                run_on_community_tokio(&handle, async move { facade.create_post(&req).await }).await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(created)) = res {
                        let was_detail_loading = this.state.detail_loading;
                        this.reload_routes_after_cross_actor_published_post(&created.post, cx);
                        if !was_detail_loading
                            && this.state.route == CommunityRoute::PostDetail(quoted_pid.clone())
                        {
                            this.load_post_detail(quoted_pid, cx);
                        }
                    }
                    return;
                }
                match res {
                    Ok(Ok(created)) => {
                        this.state.feed_items.insert(
                            0,
                            FeedItemDto {
                                post: created.post,
                                explanation: None,
                                rank_score: 100.0,
                                is_exploration_slot: false,
                            },
                        );
                        this.reload_detail_if_loading_post(&quoted_pid, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    pub fn toggle_bookmark(&mut self, post_id: String, cx: &mut Context<Self>) {
        let already = self
            .state
            .bookmark_pending_target
            .get(&post_id)
            .map(|(bookmarked, _)| *bookmarked)
            .unwrap_or_else(|| {
                self.state
                    .find_post(&post_id)
                    .is_some_and(|p| p.viewer_bookmarked)
            });
        if already {
            self.mirror_community_post_signal(
                &post_id,
                UserContentSignalKind::Unbookmark,
                None,
                None,
            );
            self.enqueue_bookmark_mutation(post_id, false, None, cx);
        } else {
            self.mirror_community_post_signal(
                &post_id,
                UserContentSignalKind::Bookmark,
                None,
                None,
            );
            self.enqueue_bookmark_mutation(post_id, true, Some("All".to_string()), cx);
        }
    }

    pub fn vote_poll(&mut self, post_id: String, option_id: String, cx: &mut Context<Self>) {
        let poll_ref = self
            .state
            .find_post(&post_id)
            .and_then(|p| p.poll.as_ref())
            .cloned();
        let option_ids = if let Some(ref poll) = poll_ref {
            if poll.multi_select {
                let mut selected = self
                    .state
                    .poll_vote_pending_options
                    .get(&post_id)
                    .cloned()
                    .unwrap_or_else(|| poll.viewer_voted_option_ids.clone());
                if let Some(pos) = selected.iter().position(|id| id == &option_id) {
                    if selected.len() > 1 {
                        selected.remove(pos);
                    }
                } else {
                    selected.push(option_id);
                }
                selected
            } else {
                vec![option_id]
            }
        } else {
            vec![option_id]
        };
        if !self.state.poll_vote_last_synced.contains_key(&post_id) {
            if let Some(poll) = poll_ref {
                self.state.poll_vote_last_synced.insert(post_id.clone(), poll);
            }
        }
        self.state
            .poll_vote_pending_options
            .insert(post_id.clone(), option_ids.clone());
        self.state
            .apply_optimistic_poll_options(&post_id, &option_ids);
        cx.notify();
        if self.state.poll_vote_in_flight.contains_key(&post_id) {
            self.state.poll_vote_dirty.insert(post_id);
            return;
        }
        self.flush_poll_vote_sync(post_id, cx);
    }

    fn flush_poll_vote_sync(&mut self, post_id: String, cx: &mut Context<Self>) {
        let Some(target_option_ids) = self
            .state
            .poll_vote_pending_options
            .get(&post_id)
            .cloned()
        else {
            self.state.poll_vote_dirty.remove(&post_id);
            self.state.poll_vote_last_synced.remove(&post_id);
            return;
        };
        self.state.poll_vote_dirty.remove(&post_id);
        self.state.poll_vote_flight_seq = self.state.poll_vote_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.poll_vote_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .poll_vote_in_flight
            .insert(post_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        let req_options = target_option_ids.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(
                    facade
                        .vote_poll(&pid, &CommunityPollVoteRequest { option_ids: req_options })
                        .await,
                )
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    return;
                }
                if this.state.poll_vote_in_flight.get(&post_id).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.poll_vote_in_flight.remove(&post_id);
                match res {
                    Ok(Ok(poll)) => {
                        this.state
                            .poll_vote_last_synced
                            .insert(post_id.clone(), poll.clone());
                        let is_dirty = this.state.poll_vote_dirty.remove(&post_id);
                        if is_dirty
                            && this
                                .state
                                .poll_vote_pending_options
                                .get(&post_id)
                                .is_some_and(|want| want != &target_option_ids)
                        {
                            this.flush_poll_vote_sync(post_id, cx);
                            return;
                        }
                        this.state.poll_vote_pending_options.remove(&post_id);
                        this.state.poll_vote_last_synced.remove(&post_id);
                        this.state.reconcile_poll(&post_id, poll);
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.state.poll_vote_dirty.remove(&post_id);
                        this.state.poll_vote_pending_options.remove(&post_id);
                        if let Some(snap) = this.state.poll_vote_last_synced.remove(&post_id) {
                            this.state.reconcile_poll(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.poll_vote_dirty.remove(&post_id);
                        this.state.poll_vote_pending_options.remove(&post_id);
                        if let Some(snap) = this.state.poll_vote_last_synced.remove(&post_id) {
                            this.state.reconcile_poll(&post_id, snap);
                        }
                        this.reload_detail_if_loading_post(&post_id, true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn give_award(&mut self, post_id: String, award_kind: String, cx: &mut Context<Self>) {
        self.state.active_popover = None;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        let pid_cb = post_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(
                    facade
                        .give_post_award(
                            &post_id,
                            &GiveAwardRequest {
                                award_kind,
                                message: None,
                            },
                        )
                        .await,
                )
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_detail_if_loading_post(&pid_cb, true, cx);
                    }
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        this.state.reconcile_awards(&resp);
                        this.reload_detail_if_loading_post(&pid_cb, true, cx);
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn record_signal(
        &mut self,
        post_id: String,
        kind: EngagementSignalKind,
        target_actor_id: Option<String>,
        community_slug: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.state.active_popover = None;
        if kind == EngagementSignalKind::NotInterested || kind == EngagementSignalKind::HidePost {
            self.state.hidden_post_ids.insert(post_id.clone());
        }
        let lang = self.language_id.clone();
        let toast = match kind {
            EngagementSignalKind::NotInterested => {
                tr_str(&lang, "已减少此类内容推荐", "We will show fewer posts like this")
            }
            EngagementSignalKind::ShowMore => {
                tr_str(&lang, "已记录偏好，将为你推荐更多类似内容", "Got it — we will show more like this")
            }
            _ => tr_str(&lang, "反馈已提交", "Feedback recorded"),
        }
        .to_string();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: toast,
                is_error: false,
            },
            cx,
        );
        let mapped_sig = match kind {
            EngagementSignalKind::ShowMore => Some(UserContentSignalKind::ShowMore),
            EngagementSignalKind::NotInterested => Some(UserContentSignalKind::NotInterested),
            EngagementSignalKind::HidePost | EngagementSignalKind::Report => {
                Some(UserContentSignalKind::Hide)
            }
            EngagementSignalKind::Click => Some(UserContentSignalKind::Click),
            EngagementSignalKind::Like | EngagementSignalKind::Upvote => {
                Some(UserContentSignalKind::Like)
            }
            EngagementSignalKind::Bookmark => Some(UserContentSignalKind::Bookmark),
            EngagementSignalKind::Share | EngagementSignalKind::Repost => {
                Some(UserContentSignalKind::Share)
            }
            _ => None,
        };
        if let Some(sig_kind) = mapped_sig {
            self.mirror_community_post_signal(
                &post_id,
                sig_kind,
                target_actor_id.as_deref(),
                community_slug.as_deref(),
            );
        }
        let req = RecordSignalRequest {
            post_id,
            kind,
            dwell_ms: None,
            reason: None,
            target_actor_id,
            community_slug,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = run_on_community_tokio(&handle, async move { facade.record_signal(&req).await })
                .await;
        })
        .detach();
    }

    pub fn switch_active_actor(&mut self, actor_id: String, cx: &mut Context<Self>) {
        if actor_id.trim().is_empty() {
            return;
        }
        self.state.active_actor_id = actor_id.clone();
        self.state.active_popover = None;
        self.facade.set_active_actor_id(Some(actor_id));

        // Monotonic ABA-proof actor-switch epoch — fenced across all actor-scoped callbacks.
        // Intentionally does NOT bump `identities_gen` (account-wide owned identities list).
        self.state.actor_switch_gen = self.state.actor_switch_gen.wrapping_add(1);
        let my_actor_gen = self.state.actor_switch_gen;

        // 1. Synchronously scrub ALL viewer-specific flags across retained caches and drop
        //    off-route secondary snapshots so previous actor permissions/blocks/votes never leak
        //    or shadow the new actor's freshly loaded state.
        self.state.scrub_viewer_state_on_actor_switch();
        self.emit_action(CommunityWorkspaceAction::UnreadCountChanged(0), cx);
        self.state.mod_community = None;
        self.state.mod_queue.clear();
        self.state.mod_logs.clear();
        self.state.mod_error = None;
        if !matches!(self.state.route, CommunityRoute::ModQueue(Some(_))) {
            self.state.mod_slug = None;
        }

        // 2. Unconditionally bump ALL actor-scoped generation counters & reset loading/busy flags
        //    BEFORE active-route reloads so NO stale off-route fetch or mutation can write back.
        self.state.mod_gen = self.state.mod_gen.wrapping_add(1);
        self.state.automod_rules_gen = self.state.automod_rules_gen.wrapping_add(1);
        self.state.mod_loading = false;
        self.state.automod_draft.saving = false;
        self.state.automod_draft.error = None;
        self.state.automod_in_flight.clear();
        self.state.automod_dirty.clear();
        self.state.automod_reset_draft_pending.clear();
        self.state.automod_last_synced.clear();
        self.state.post_vote_in_flight.clear();
        self.state.post_vote_dirty.clear();
        self.state.post_vote_pending_dir.clear();
        self.state.post_vote_last_synced.clear();
        self.state.quick_post_submitting = false;
        self.state.hidden_post_ids.clear();
        self.state.post_like_in_flight.clear();
        self.state.post_like_pending_toggle.clear();
        self.state.post_like_pending_liked.clear();
        self.state.post_like_last_synced.clear();
        self.state.post_repost_in_flight.clear();
        self.state.post_repost_pending_toggle.clear();
        self.state.post_repost_pending_target.clear();
        self.state.post_repost_last_synced.clear();
        self.state.poll_vote_in_flight.clear();
        self.state.poll_vote_dirty.clear();
        self.state.poll_vote_pending_options.clear();
        self.state.poll_vote_last_synced.clear();
        self.state.comment_vote_in_flight.clear();
        self.state.comment_vote_dirty.clear();
        self.state.comment_vote_pending_dir.clear();
        self.state.comment_vote_last_synced.clear();
        self.state.comment_like_in_flight.clear();
        self.state.comment_like_pending_toggle.clear();
        self.state.comment_like_pending_liked.clear();
        self.state.comment_like_last_synced.clear();

        self.state.community_gen = self.state.community_gen.wrapping_add(1);
        self.state.communities_loading = false;
        self.state.community_loading = false;
        self.state.community_loading_more = false;
        self.state.community_wiki_editing = false;
        self.state.community_wiki_saving = false;
        self.state.community_wiki_save_seq = self.state.community_wiki_save_seq.wrapping_add(1);
        self.state.community_rules_saving = false;
        self.state.community_rules_save_seq = self.state.community_rules_save_seq.wrapping_add(1);
        self.state.create_community.submitting = false;
        self.state.community_join_in_flight.clear();
        self.state.community_join_dirty.clear();
        self.state.community_join_pending_target.clear();
        self.state.community_join_last_synced.clear();

        self.state.profile_gen = self.state.profile_gen.wrapping_add(1);
        self.state.profile_loading = false;
        self.state.recommended_actors_gen = self.state.recommended_actors_gen.wrapping_add(1);
        self.state.recommended_actors_loading = false;
        self.state.edit_profile.submitting = false;
        self.state.actor_mute_in_flight.clear();
        self.state.actor_mute_dirty.clear();
        self.state.actor_mute_pending_target.clear();
        self.state.actor_mute_last_synced.clear();
        self.state.actor_block_in_flight.clear();
        self.state.actor_block_dirty.clear();
        self.state.actor_block_pending_target.clear();
        self.state.actor_block_chain_had_block.clear();
        self.state.actor_block_last_synced.clear();
        self.state.actor_follow_in_flight.clear();
        self.state.actor_follow_dirty.clear();
        self.state.actor_follow_pending_target.clear();
        self.state.actor_follow_last_synced.clear();

        // CRITICAL: Do NOT clear `detail_post = None` synchronously — same-tick reply/delete
        // calls right after `switch_active_actor` on PostDetail depend on `detail_post` staying
        // available until the fresh actor-scoped `load_post_detail` completes.
        self.state.detail_gen = self.state.detail_gen.wrapping_add(1);
        self.state.detail_loading = false;
        self.state.detail_editing_comment_id = None;
        self.state.detail_edit_comment_draft.clear();
        if self.state.active_input == ActiveCommunityInput::DetailEditComment {
            self.state.blur_input();
        }
        self.state.detail_edit_comment_saving = false;
        self.state.detail_edit_comment_save_seq =
            self.state.detail_edit_comment_save_seq.wrapping_add(1);
        self.state.detail_summon_pending = false;
        self.state.detail_summon_feedback = None;
        self.state.detail_loading_more_comment_ids.clear();
        self.state.detail_comment_more_cursors.clear();

        self.state.search_gen = self.state.search_gen.wrapping_add(1);
        self.state.search_loading = false;

        self.state.algo_prefs_gen = self.state.algo_prefs_gen.wrapping_add(1);

        self.state.saved_gen = self.state.saved_gen.wrapping_add(1);
        self.state.saved_loading = false;
        self.state.saved_items.clear();
        self.state.bookmark_moving_post_id = None;
        self.state.bookmark_state_epoch = self.state.bookmark_state_epoch.wrapping_add(1);
        self.state.bookmark_in_flight.clear();
        self.state.bookmark_dirty.clear();
        self.state.bookmark_pending_target.clear();
        self.state.bookmark_last_synced.clear();
        self.state.bookmark_cached_items.clear();
        self.state.bookmark_recent_overrides.clear();

        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        self.state.list_feed_gen = self.state.list_feed_gen.wrapping_add(1);
        self.state.list_feed_loading = false;
        self.state.list_feed_items.clear();
        self.state.list_membership_gen = self.state.list_membership_gen.wrapping_add(1);
        self.state.list_membership_in_flight.clear();
        self.state.list_membership_dirty.clear();
        self.state.list_membership_needs_feed_reload.clear();
        self.state.list_membership_last_synced.clear();
        self.state
            .list_membership_last_synced_editor_pinned_flight
            .clear();
        self.state.list_membership_toggle_seq.clear();
        self.state.list_deleting.clear();
        self.state.list_editor.submitting = false;
        let next_actor_id = self.state.active_actor_id.clone();
        self.state
            .lists
            .retain(|l| !l.is_private || l.owner_actor_id == next_actor_id);
        if let Some(ref sel) = self.state.selected_list_id {
            if !self.state.lists.iter().any(|l| &l.list_id == sel) {
                self.state.selected_list_id = None;
            }
        }

        self.state.composer.drafts_gen = self.state.composer.drafts_gen.wrapping_add(1);
        self.state.composer.drafts_loading = false;
        self.state.composer.submitting = false;
        self.state.composer.drafts.clear();
        self.state.bot_studio_test_submitting = false;

        let lang = self.language_id.clone();
        let handle = self
            .state
            .active_actor()
            .map(|a| a.handle.clone())
            .unwrap_or_else(|| self.state.active_actor_id.clone());
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if lang.starts_with("zh") {
                    format!("已切换为 @{handle} 身份")
                } else {
                    format!("Now acting as @{handle}")
                },
                is_error: false,
            },
            cx,
        );
        self.load_feed(cx);
        self.load_notifications(cx);

        // Generation-guarded communities & recommended-actors refreshes for the new actor's
        // viewer_role / follow / mute / block state, and automatic ModQueue re-evaluation.
        self.reload_communities_list(cx);
        self.reload_recommended_actors(cx);

        // Off-route concurrent refresh of lists for the new actor (e.g. LeftNav pinned lists).
        if !matches!(self.state.route, CommunityRoute::BookmarksLists) {
            let my_lists_gen = self.state.lists_gen;
            let list_facade = self.facade.clone();
            let list_rt = list_facade.runtime_handle().clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res =
                    run_on_community_tokio(&list_rt, async move { list_facade.list_lists().await })
                        .await;
                let _ = weak.update(app, |this, cx| {
                    if this.state.lists_gen != my_lists_gen
                        || this.state.actor_switch_gen != my_actor_gen
                    {
                        return;
                    }
                    if let Ok(Ok(l)) = res {
                        this.state.merge_refreshed_lists(l.lists);
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        // Reload active non-feed route for the newly selected actor.
        let active_route = self.state.route.clone();
        match active_route {
            CommunityRoute::Feed | CommunityRoute::Notifications => {}
            CommunityRoute::ModQueue(Some(slug)) => self.load_mod_queue(slug, cx),
            CommunityRoute::ModQueue(None) => {
                // Will auto-select & load once refreshed `communities` arrives above.
                self.state.mod_slug = None;
                cx.notify();
            }
            other => self.load_data_for_route(&other, cx),
        }
    }

    pub fn toggle_join_community(&mut self, slug: String, join: bool, cx: &mut Context<Self>) {
        let slug_key = slug.to_ascii_lowercase();
        if !self.state.community_join_last_synced.contains_key(&slug_key) {
            let orig = self
                .state
                .find_community(&slug)
                .map(|c| (c.is_joined, c.member_count, c.viewer_role))
                .unwrap_or((!join, 0, None));
            self.state
                .community_join_last_synced
                .insert(slug_key.clone(), orig);
        }
        self.state
            .community_join_pending_target
            .insert(slug_key.clone(), join);
        // Optimistically updates ONLY `is_joined` & `member_count` — NEVER `viewer_role`.
        self.state.apply_optimistic_join(&slug, join);
        cx.notify();
        if self.state.community_join_in_flight.contains_key(&slug_key) {
            self.state.community_join_dirty.insert(slug_key);
            return;
        }
        self.flush_community_join_sync(slug, cx);
    }

    fn flush_community_join_sync(&mut self, slug: String, cx: &mut Context<Self>) {
        let slug_key = slug.to_ascii_lowercase();
        let Some(target_join) = self
            .state
            .community_join_pending_target
            .get(&slug_key)
            .copied()
        else {
            self.state.community_join_dirty.remove(&slug_key);
            self.state.community_join_last_synced.remove(&slug_key);
            return;
        };
        self.state.community_join_dirty.remove(&slug_key);
        self.state.community_join_flight_seq =
            self.state.community_join_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.community_join_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .community_join_in_flight
            .insert(slug_key.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let req_slug = slug.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == submitter_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(if target_join {
                    facade.join_community(&req_slug).await
                } else {
                    facade.leave_community(&req_slug).await
                })
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != submitter_actor_id
                {
                    if let Ok(Ok(ref resp)) = res {
                        this.reload_community_join_route_if_loading(&resp.community_slug, cx);
                    }
                    return;
                }
                if this.state.community_join_in_flight.get(&slug_key).copied()
                    != Some(my_flight_seq)
                {
                    return;
                }
                this.state.community_join_in_flight.remove(&slug_key);
                match res {
                    Ok(Ok(resp)) => {
                        this.state.community_join_last_synced.insert(
                            slug_key.clone(),
                            (resp.is_joined, resp.member_count, resp.viewer_role),
                        );
                        let is_dirty = this.state.community_join_dirty.remove(&slug_key);
                        if is_dirty
                            && this
                                .state
                                .community_join_pending_target
                                .get(&slug_key)
                                .copied()
                                .is_some_and(|want| want != target_join)
                        {
                            this.flush_community_join_sync(slug, cx);
                            return;
                        }
                        this.state.community_join_pending_target.remove(&slug_key);
                        this.state.community_join_last_synced.remove(&slug_key);
                        this.state.reconcile_join(&resp);
                        this.reload_community_join_route_if_loading(&resp.community_slug, cx);
                    }
                    Ok(Err(e)) => {
                        this.state.community_join_dirty.remove(&slug_key);
                        this.state.community_join_pending_target.remove(&slug_key);
                        if let Some(snap) = this.state.community_join_last_synced.remove(&slug_key)
                        {
                            this.state.rollback_join(&slug, snap);
                        }
                        this.reload_community_join_route_if_loading(&slug, cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.community_join_dirty.remove(&slug_key);
                        this.state.community_join_pending_target.remove(&slug_key);
                        if let Some(snap) = this.state.community_join_last_synced.remove(&slug_key)
                        {
                            this.state.rollback_join(&slug, snap);
                        }
                        this.reload_community_join_route_if_loading(&slug, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_follow_actor(&mut self, actor_id: String, follow: bool, cx: &mut Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可关注创作者",
            "Sign in to follow creators",
            cx,
        ) {
            return;
        }
        if actor_id == self.state.active_actor_id {
            return;
        }
        if self
            .state
            .actor_block_pending_target
            .get(&actor_id)
            .copied()
            == Some(true)
            || self.state.actor_block_chain_had_block.contains(&actor_id)
            || self
                .state
                .find_actor(&actor_id)
                .is_some_and(|a| a.is_blocked)
        {
            return;
        }
        if !self.state.actor_follow_last_synced.contains_key(&actor_id) {
            let orig = self
                .state
                .find_actor(&actor_id)
                .map(|a| (a.is_following, a.followers_count))
                .unwrap_or((!follow, 0));
            self.state
                .actor_follow_last_synced
                .insert(actor_id.clone(), orig);
        }
        self.state
            .actor_follow_pending_target
            .insert(actor_id.clone(), follow);
        self.state.apply_optimistic_follow(&actor_id, follow);
        cx.notify();
        if self.state.actor_follow_in_flight.contains_key(&actor_id)
            || self.state.actor_block_in_flight.contains_key(&actor_id)
            || self.state.actor_block_dirty.contains(&actor_id)
        {
            self.state.actor_follow_dirty.insert(actor_id);
            return;
        }
        self.flush_actor_follow_sync(actor_id, cx);
    }

    pub(super) fn flush_actor_follow_sync(&mut self, actor_id: String, cx: &mut Context<Self>) {
        let Some(target_follow) = self
            .state
            .actor_follow_pending_target
            .get(&actor_id)
            .copied()
        else {
            self.state.actor_follow_dirty.remove(&actor_id);
            self.state.actor_follow_last_synced.remove(&actor_id);
            return;
        };
        self.state.actor_follow_dirty.remove(&actor_id);
        self.state.actor_follow_flight_seq = self.state.actor_follow_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.actor_follow_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .actor_follow_in_flight
            .insert(actor_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let aid = actor_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_same_actor = weak
                .read_with(app, |this, _| {
                    this.state.actor_switch_gen == my_actor_gen
                        && this.state.active_actor_id == expected_actor_id
                })
                .unwrap_or(false);
            if !still_same_actor {
                return;
            }
            let raw_res = run_on_community_tokio(&handle, async move {
                if facade.active_actor_id() != expected_facade_actor {
                    return None;
                }
                Some(if target_follow {
                    facade.follow_actor(&aid).await
                } else {
                    facade.unfollow_actor(&aid).await
                })
            })
            .await;
            let res = match raw_res {
                Ok(Some(inner)) => Ok(inner),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_actor_route_if_loading(cx);
                    }
                    return;
                }
                if this.state.actor_follow_in_flight.get(&actor_id).copied()
                    != Some(my_flight_seq)
                {
                    return;
                }
                this.state.actor_follow_in_flight.remove(&actor_id);
                // Cross-lane Follow -> Block serialization: update block rollback baseline from
                // settled Follow, never set `is_following = true` onto a blocked actor, and launch
                // any deferred Block flight strictly after Follow settles.
                let block_superseding = this.state.actor_block_dirty.contains(&actor_id)
                    || this
                        .state
                        .actor_block_pending_target
                        .get(&actor_id)
                        .copied()
                        == Some(true)
                    || this.state.actor_block_chain_had_block.contains(&actor_id)
                    || this
                        .state
                        .find_actor(&actor_id)
                        .is_some_and(|a| a.is_blocked);
                if block_superseding {
                    if let Ok(Ok(ref resp)) = res {
                        if let Some(entry) = this.state.actor_block_last_synced.get_mut(&actor_id) {
                            entry.1 = resp.is_following;
                            entry.2 = resp.followers_count;
                        }
                    }
                    this.state.actor_follow_dirty.remove(&actor_id);
                    this.state.actor_follow_pending_target.remove(&actor_id);
                    this.state.actor_follow_last_synced.remove(&actor_id);
                    if !this.state.actor_block_in_flight.contains_key(&actor_id)
                        && this.state.actor_block_dirty.contains(&actor_id)
                    {
                        this.flush_actor_block_sync(actor_id, cx);
                    }
                    cx.notify();
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        this.state.actor_follow_last_synced.insert(
                            actor_id.clone(),
                            (resp.is_following, resp.followers_count),
                        );
                        let is_dirty = this.state.actor_follow_dirty.remove(&actor_id);
                        if is_dirty
                            && this
                                .state
                                .actor_follow_pending_target
                                .get(&actor_id)
                                .copied()
                                .is_some_and(|want| want != target_follow)
                        {
                            this.flush_actor_follow_sync(actor_id, cx);
                            return;
                        }
                        this.state.actor_follow_pending_target.remove(&actor_id);
                        this.state.actor_follow_last_synced.remove(&actor_id);
                        this.state.reconcile_follow(&resp);
                        this.reload_actor_route_if_loading(cx);
                    }
                    Ok(Err(e)) => {
                        this.state.actor_follow_dirty.remove(&actor_id);
                        this.state.actor_follow_pending_target.remove(&actor_id);
                        if let Some(snap) = this.state.actor_follow_last_synced.remove(&actor_id) {
                            this.state.rollback_follow(&actor_id, snap);
                        }
                        this.reload_actor_route_if_loading(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {
                        this.state.actor_follow_dirty.remove(&actor_id);
                        this.state.actor_follow_pending_target.remove(&actor_id);
                        if let Some(snap) = this.state.actor_follow_last_synced.remove(&actor_id) {
                            this.state.rollback_follow(&actor_id, snap);
                        }
                        this.reload_actor_route_if_loading(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn handle_rich_text_action(&mut self, action: RichTextAction, cx: &mut Context<Self>) {
        self.state.card_child_click_consumed = true;
        match action {
            RichTextAction::ToggleSpoiler(mid, idx) => {
                if !self.state.revealed_spoilers.remove(&(mid, idx)) {
                    self.state.revealed_spoilers.insert((mid, idx));
                }
                cx.notify();
            }
            RichTextAction::ToggleBlockquote(mid, idx) => {
                if !self.state.expanded_quotes.remove(&(mid, idx)) {
                    self.state.expanded_quotes.insert((mid, idx));
                }
                cx.notify();
            }
            RichTextAction::CopyCode(code) => {
                cx.write_to_clipboard(ClipboardItem::new_string(code));
                let lang = self.language_id.clone();
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: tr_str(&lang, "代码已复制到剪贴板", "Code copied to clipboard")
                            .to_string(),
                        is_error: false,
                    },
                    cx,
                );
            }
            RichTextAction::OpenUrl(url) | RichTextAction::OpenUrlExternal(url) => {
                if let Some(slug) = url.strip_prefix("tg://community/") {
                    self.navigate_to(CommunityRoute::CommunityPage(slug.to_string()), cx);
                } else {
                    self.emit_action(CommunityWorkspaceAction::OpenExternalUrl(url), cx);
                }
            }
            RichTextAction::ClickMention(mention) => {
                let clean = mention.trim_start_matches('@').to_string();
                self.open_actor_profile(clean, cx);
            }
            RichTextAction::ClickHashtag(tag) => {
                self.open_explore_with_query(tag, cx);
            }
            RichTextAction::ClickBotCommand(cmd) => {
                self.open_explore_with_query(cmd, cx);
            }
        }
    }
}

impl CommunityWorkspace {
    // -------------------------------------------------------------------------
    // Live-Data Secondary Route Async Operations
    // -------------------------------------------------------------------------

    pub fn load_post_detail(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.detail_gen = self.state.detail_gen.wrapping_add(1);
        let my_gen = self.state.detail_gen;
        let from_notif = std::mem::take(&mut self.state.detail_opened_from_notification);
        let is_same_post = self
            .state
            .detail_post
            .as_ref()
            .is_some_and(|d| d.post.post_id == post_id);
        if !is_same_post {
            self.state.detail_post = None;
            self.state.detail_editing_comment_id = None;
            self.state.detail_edit_comment_draft.clear();
            self.state.detail_edit_comment_saving = false;
            self.state.detail_edit_comment_save_seq =
                self.state.detail_edit_comment_save_seq.wrapping_add(1);
            self.state.detail_summon_feedback = None;
            self.state.detail_reply_parent_id = None;
            if !from_notif {
                self.state.detail_focused_comment_id = None;
            }
        }
        self.state.detail_comment_more_cursors.clear();
        self.state.detail_loading_more_comment_ids.clear();
        self.state.detail_error = None;
        self.state.detail_loading = true;
        let sort = self.state.detail_comment_sort;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_post(&post_id, Some(sort)).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.detail_gen != my_gen {
                    return;
                }
                this.state.detail_loading = false;
                match res {
                    Ok(Ok(mut det)) => {
                        this.state.overlay_in_flight_post_detail(&mut det);
                        this.state.detail_post = Some(det);
                        this.state.detail_error = None;
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        this.state.detail_post = None;
                        this.state.detail_error = Some(msg.clone());
                        this.state.detail_focused_comment_id = None;
                        if from_notif {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: format!(
                                        "{} ({msg})",
                                        tr_str(
                                            &lang,
                                            "目标帖子已被删除或不可访问",
                                            "Target post has been deleted or is unavailable",
                                        )
                                    ),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        this.state.detail_post = None;
                        this.state.detail_error = Some(e.clone());
                        this.state.detail_focused_comment_id = None;
                        if from_notif {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e,
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_detail_reply(&mut self, cx: &mut Context<Self>) {
        let Some((post_id, is_locked, status)) = self
            .state
            .detail_post
            .as_ref()
            .map(|d| (d.post.post_id.clone(), d.post.is_locked, d.post.status))
        else {
            return;
        };
        let lang = self.language_id.clone();
        if is_locked || status == PostStatus::Deleted {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(
                        &lang,
                        "该帖子已锁定或已删除，无法发表新回复",
                        "Cannot reply to a locked or deleted post",
                    )
                    .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let body = self.state.detail_reply_draft.trim().to_string();
        if body.is_empty() {
            return;
        }
        let parent_id = self.state.detail_reply_parent_id.clone();
        let req = CreateCommentRequest {
            parent_comment_id: parent_id,
            body,
            media: Vec::new(),
            is_mod_distinguished: false,
        };
        if let Err(err) = validate_create_comment_request(&req) {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: err.to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        self.state.detail_reply_parent_id = None;
        self.state.detail_reply_draft.clear();
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_pid = post_id.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.create_comment(&post_id, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(ref resp)) = res {
                        if !resp.comment.is_removed && !resp.comment.is_deleted {
                            this.state.visit_post_mut(&reload_pid, |p| {
                                p.comments_count = p.comments_count.saturating_add(1);
                            });
                        }
                        if this.state.route == CommunityRoute::PostDetail(reload_pid.clone()) {
                            if this.state.feed_loading || this.state.feed_loading_more {
                                this.load_feed(cx);
                            }
                            this.load_post_detail(reload_pid, cx);
                        } else {
                            this.reload_detail_if_loading_post(&reload_pid, true, cx);
                        }
                        cx.notify();
                    }
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        if !resp.comment.is_removed && !resp.comment.is_deleted {
                            this.state.visit_post_mut(&reload_pid, |p| {
                                p.comments_count = p.comments_count.saturating_add(1);
                            });
                            if let Some(ref mut prof) = this.state.actor_profile {
                                if prof.actor.actor_id == resp.comment.author_actor_id
                                    && !prof
                                        .recent_comments
                                        .iter()
                                        .any(|c| c.comment_id == resp.comment.comment_id)
                                {
                                    prof.recent_comments.insert(0, resp.comment);
                                }
                            }
                        }
                        if this.state.route == CommunityRoute::PostDetail(reload_pid.clone()) {
                            if this.state.feed_loading || this.state.feed_loading_more {
                                this.load_feed(cx);
                            }
                            this.load_post_detail(reload_pid, cx);
                        } else {
                            this.reload_detail_if_loading_post(&reload_pid, true, cx);
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn summon_bot_on_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        let bot_id = self
            .state
            .recommended_actors
            .iter()
            .find(|a| a.actor_kind.is_bot_like())
            .map(|a| a.actor_id.clone());
        self.summon_bot_with_options(
            post_id,
            bot_id,
            Some("Join this discussion with a thoughtful perspective.".to_string()),
            None,
            cx,
        );
    }

    pub fn load_community_page(&mut self, slug: String, cx: &mut Context<Self>) {
        self.state.community_gen = self.state.community_gen.wrapping_add(1);
        let my_gen = self.state.community_gen;
        if self
            .state
            .community_detail
            .as_ref()
            .is_some_and(|d| !d.community.slug.eq_ignore_ascii_case(&slug))
        {
            self.state.community_detail = None;
            self.state.community_posts.clear();
            self.state.community_selected_flair = None;
            self.state.community_wiki_editing = false;
            self.state.community_wiki_preview_rev = None;
            self.state.community_wiki_saving = false;
            self.state.community_wiki_save_seq =
                self.state.community_wiki_save_seq.wrapping_add(1);
            self.state.community_rules_saving = false;
            self.state.community_rules_save_seq =
                self.state.community_rules_save_seq.wrapping_add(1);
            self.state.community_next_cursor = None;
        }
        self.state.community_error = None;
        self.state.community_loading = true;
        self.state.community_loading_more = false;
        let sort = self.state.community_sort;
        let time_window = self.state.community_time_window;
        let actor_filter = self.state.community_actor_filter;
        let flair = self.state.community_selected_flair.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let detail = facade.get_community(&slug).await;
                let feed = if detail.is_ok() {
                    facade
                        .get_feed(&FeedRequestDto {
                            tab: FeedTab::Community(slug),
                            sort,
                            time_window,
                            actor_filter,
                            flair,
                            limit: 25,
                            ..Default::default()
                        })
                        .await
                        .ok()
                } else {
                    None
                };
                (detail, feed)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.community_gen != my_gen {
                    return;
                }
                this.state.community_loading = false;
                match res {
                    Ok((Ok(mut detail), mut feed)) => {
                        this.state
                            .overlay_in_flight_community_mutations(&mut detail.community);
                        for p in &mut detail.pinned_posts {
                            this.state.overlay_in_flight_post_mutations(p);
                        }
                        for m in &mut detail.moderators {
                            this.state.overlay_in_flight_actor_mutations(m);
                        }
                        if let Some(ref mut f) = feed {
                            this.state.overlay_in_flight_feed_items(&mut f.items);
                        }
                        this.state.community_detail = Some(detail);
                        if let Some(f) = feed {
                            this.state.community_posts = f.items;
                            this.state.community_next_cursor = f.next_cursor;
                        } else {
                            this.state.community_posts.clear();
                            this.state.community_next_cursor = None;
                        }
                        this.state.community_error = None;
                    }
                    Ok((Err(e), _)) => {
                        this.state.community_detail = None;
                        this.state.community_posts.clear();
                        this.state.community_next_cursor = None;
                        this.state.community_error = Some(e.to_string());
                    }
                    Err(e) => {
                        this.state.community_detail = None;
                        this.state.community_posts.clear();
                        this.state.community_next_cursor = None;
                        this.state.community_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_actor_profile(&mut self, handle_or_id: String, cx: &mut Context<Self>) {
        self.state.profile_gen = self.state.profile_gen.wrapping_add(1);
        let my_gen = self.state.profile_gen;
        let norm_target = handle_or_id.trim().trim_start_matches('@');
        if self.state.actor_profile.as_ref().is_some_and(|p| {
            !p.actor.handle.eq_ignore_ascii_case(norm_target) && p.actor.actor_id != norm_target
        }) {
            self.state.actor_profile = None;
        }
        self.state.profile_error = None;
        self.state.profile_loading = true;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_actor_profile(&handle_or_id).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.profile_gen != my_gen {
                    return;
                }
                this.state.profile_loading = false;
                match res {
                    Ok(Ok(mut prof)) => {
                        this.state.overlay_in_flight_actor_mutations(&mut prof.actor);
                        for p in &mut prof.recent_posts {
                            this.state.overlay_in_flight_post_mutations(p);
                        }
                        this.state
                            .overlay_in_flight_comments(&mut prof.recent_comments);
                        this.state.actor_profile = Some(prof);
                        this.state.profile_error = None;
                    }
                    Ok(Err(e)) => {
                        this.state.actor_profile = None;
                        this.state.profile_error = Some(e.to_string());
                    }
                    Err(e) => {
                        this.state.actor_profile = None;
                        this.state.profile_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    pub fn execute_search(
        &mut self,
        query: String,
        tab: CommunitySearchTab,
        cx: &mut Context<Self>,
    ) {
        self.state.search_gen = self.state.search_gen.wrapping_add(1);
        let my_gen = self.state.search_gen;
        self.state.search_tab = tab;
        self.state.search_loading = true;
        self.state.search_error = None;
        let req = build_search_request(&query, tab, self.state.search_sort);
        let req_for_filter = req.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res =
                run_on_community_tokio(&handle, async move { facade.search(&req).await }).await;
            let _ = weak.update(app, |this, cx| {
                if this.state.search_gen != my_gen {
                    return;
                }
                this.state.search_loading = false;
                match res {
                    Ok(Ok(sr)) => {
                        let mut filtered = filter_search_result_by_operators(&req_for_filter, sr);
                        for p in &mut filtered.posts {
                            this.state.overlay_in_flight_post_mutations(p);
                        }
                        for a in &mut filtered.actors {
                            this.state.overlay_in_flight_actor_mutations(a);
                        }
                        for c in &mut filtered.communities {
                            this.state.overlay_in_flight_community_mutations(c);
                        }
                        this.state.search_result = Some(filtered);
                        this.state.search_error = None;
                    }
                    Ok(Err(e)) => {
                        this.state.search_error = Some(e.to_string());
                    }
                    Err(e) => {
                        this.state.search_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_notifications(&mut self, cx: &mut Context<Self>) {
        self.state.notifications_gen = self.state.notifications_gen.wrapping_add(1);
        let my_notif_gen = self.state.notifications_gen;
        self.state.notifications_loading = true;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_notifications(None, Some(40), None).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.notifications_gen != my_notif_gen {
                    return;
                }
                this.state.notifications_loading = false;
                this.state.bsky_notif_refresh_pill_visible = false;
                if let Ok(Ok(resp)) = res {
                    let unread = resp.unread_count.min(u32::MAX as u64) as u32;
                    this.state.notifications = resp.notifications;
                    this.state.unread_notifications = unread;
                    this.emit_action(CommunityWorkspaceAction::UnreadCountChanged(unread), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn mark_all_notifications_read(&mut self, cx: &mut Context<Self>) {
        self.state.notifications_gen = self.state.notifications_gen.wrapping_add(1);
        let my_notif_gen = self.state.notifications_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        self.state.notifications_loading = false;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade
                    .mark_notifications_read(&MarkNotificationsReadRequest { notif_ids: None })
                    .await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        let unread = resp.unread_count.min(u32::MAX as u64) as u32;
                        if this.state.notifications_gen == my_notif_gen {
                            this.state.notifications_loading = false;
                            this.state.unread_notifications = unread;
                            for n in &mut this.state.notifications {
                                n.is_read = true;
                            }
                            this.emit_action(
                                CommunityWorkspaceAction::UnreadCountChanged(unread),
                                cx,
                            );
                        } else if this.state.notifications_loading
                            || this.state.unread_notifications != unread
                            || this.state.notifications.iter().any(|n| !n.is_read)
                        {
                            this.load_notifications(cx);
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                        this.load_notifications(cx);
                    }
                    Err(_) => {
                        this.load_notifications(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn load_saved_posts(&mut self, cx: &mut Context<Self>) {
        self.state.saved_gen = self.state.saved_gen.wrapping_add(1);
        let my_gen = self.state.saved_gen;
        self.state.lists_gen = self.state.lists_gen.wrapping_add(1);
        let my_lists_gen = self.state.lists_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let my_bookmark_epoch = self.state.bookmark_state_epoch;
        self.state.saved_loading = true;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let saved = facade
                    .get_feed(&FeedRequestDto {
                        tab: FeedTab::Saved,
                        limit: 50,
                        ..Default::default()
                    })
                    .await
                    .ok();
                let lists = facade.list_lists().await.ok();
                (saved, lists)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.saved_gen != my_gen
                    || this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                this.state.saved_loading = false;
                if let Ok((saved, lists)) = res {
                    this.state.merge_refreshed_saved_items(
                        saved.map(|s| s.items).unwrap_or_default(),
                        my_bookmark_epoch,
                    );
                    if this.state.lists_gen == my_lists_gen {
                        if let Some(l) = lists {
                            this.state.merge_refreshed_lists(l.lists);
                        }
                    }
                    if this.state.bookmarks_section == BookmarksListsSection::Lists {
                        let sel = this
                            .state
                            .selected_list_id
                            .clone()
                            .filter(|id| this.state.lists.iter().any(|l| &l.list_id == id))
                            .or_else(|| this.state.lists.first().map(|l| l.list_id.clone()));
                        if let Some(lid) = sel {
                            this.select_list_for_preview(lid, cx);
                        }
                    }
                } else if !this.state.saved_loading {
                    this.state.bookmark_recent_overrides.clear();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_mod_queue(&mut self, slug: String, cx: &mut Context<Self>) {
        let same_slug = self
            .state
            .mod_slug
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&slug));
        self.state.mod_gen = self.state.mod_gen.wrapping_add(1);
        let my_gen = self.state.mod_gen;
        let slug_key_init = slug.to_ascii_lowercase();
        let my_automod_rules_gen = self
            .state
            .automod_rules_gen_by_slug
            .get(&slug_key_init)
            .copied()
            .unwrap_or(0);
        self.state.mod_slug = Some(slug.clone());
        self.state.mod_loading = true;
        self.state.mod_error = None;
        if !same_slug {
            self.state.automod_draft.saving = self
                .state
                .automod_in_flight
                .contains_key(&slug.to_ascii_lowercase());
        }
        let status_filter = self.state.mod_status_filter;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let detail = facade.get_community(&slug).await.ok();
                let queue = facade.get_mod_queue(&slug, status_filter, Some(40)).await;
                let logs = facade.get_mod_logs(&slug, Some(40)).await.ok();
                (detail, queue, logs)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.mod_gen != my_gen {
                    return;
                }
                this.state.mod_loading = false;
                if let Ok((detail, queue_res, logs_res)) = res {
                    if let Some(d) = detail {
                        let mut comm = d.community;
                        this.state.overlay_in_flight_community_mutations(&mut comm);
                        let slug_key = comm.slug.to_ascii_lowercase();
                        let cur_automod_rules_gen = this
                            .state
                            .automod_rules_gen_by_slug
                            .get(&slug_key)
                            .copied()
                            .unwrap_or(0);
                        let preserve_rules = this.state.automod_in_flight.contains_key(&slug_key)
                            || this.state.automod_dirty.contains(&slug_key)
                            || cur_automod_rules_gen != my_automod_rules_gen;
                        if preserve_rules {
                            if let Some(prev_rules) = this
                                .state
                                .mod_community
                                .as_ref()
                                .filter(|prev| prev.slug.eq_ignore_ascii_case(&comm.slug))
                                .map(|prev| prev.automod_rules.clone())
                                .or_else(|| {
                                    this.state
                                        .communities
                                        .iter()
                                        .find(|prev| prev.slug.eq_ignore_ascii_case(&comm.slug))
                                        .map(|prev| prev.automod_rules.clone())
                                })
                            {
                                comm.automod_rules = prev_rules;
                            }
                        }
                        if let Some(pos) = this
                            .state
                            .communities
                            .iter()
                            .position(|c| c.slug.eq_ignore_ascii_case(&comm.slug))
                        {
                            this.state.communities[pos] = comm.clone();
                        }
                        this.state.mod_community = Some(comm);
                    }
                    match queue_res {
                        Ok(q) => {
                            this.state.mod_queue = q.items;
                            this.state.mod_error = None;
                        }
                        Err(e) => {
                            this.state.mod_queue.clear();
                            this.state.mod_error = Some(e.to_string());
                        }
                    }
                    this.state.mod_logs = logs_res.map(|x| x.logs).unwrap_or_default();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn execute_mod_decision(
        &mut self,
        slug: String,
        item_id: String,
        target_kind: String,
        target_id: String,
        action: ModActionKind,
        cx: &mut Context<Self>,
    ) {
        if !self.can_moderate_community_slug(&slug) {
            let lang = self.language_id.clone();
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(
                        &lang,
                        "你当前身份没有该社区的版主权限",
                        "Active identity does not have moderator permissions for this community",
                    )
                    .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let target_kind_cb = target_kind.clone();
        let target_id_cb = target_id.clone();
        let item_id_cb = item_id.clone();
        let req = ModActionRequest {
            action,
            target_kind,
            target_id,
            reason: Some("Reviewed in Moderation Queue".to_string()),
            flair: None,
            queue_item_id: Some(item_id),
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_slug = slug.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.execute_mod_action(&slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != submitter_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        let on_mod_queue = matches!(this.state.route, CommunityRoute::ModQueue(_));
                        this.reconcile_mod_action_caches_and_routes(
                            &reload_slug,
                            action,
                            &target_kind_cb,
                            &target_id_cb,
                            None,
                            Some(item_id_cb.as_str()),
                            on_mod_queue,
                            cx,
                        );
                    }
                    return;
                }
                match res {
                    Ok(Ok(_)) => {
                        this.reconcile_mod_action_caches_and_routes(
                            &reload_slug,
                            action,
                            &target_kind_cb,
                            &target_id_cb,
                            None,
                            Some(item_id_cb.as_str()),
                            true,
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    pub(super) fn render_secondary_header(
        &self,
        title: String,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let hover_back = ob.bg_control_hover();
        let text_pri = ob.text_primary();
        let lang = self.language_id.as_str();
        div()
            .w_full()
            .h(px(38.0))
            .flex_shrink_0()
            .px(px(16.0))
            .bg(ob.bg_canvas())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id("community-secondary-back-btn")
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(hover_back).text_color(text_pri))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.go_back(cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::BackArrow, 12.0, ob.text_muted()))
                    .child(tr_str(lang, "社区", "Community")),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(ob.text_dim())
                    .child("›"),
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
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(title),
                    )
                    .when_some(subtitle, |row, sub| {
                        row.child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(sub),
                        )
                    }),
            )
    }
}

impl CommunityWorkspace {
    fn bsky_popover_card(&self, id: &'static str, width_px: f32) -> Stateful<Div> {
        let bsky = self.bsky_palette();
        div()
            .id(id)
            .w(px(width_px))
            .max_w_full()
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(rgb(bsky.bg))
            .border_1()
            .border_color(rgb(bsky.border_contrast_low))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    fn render_bsky_repost_quote_popover(&self, pid: &str, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        let post = self.state.find_post(pid).cloned();
        let already_reposted = post.as_ref().is_some_and(|p| p.viewer_reposted);
        let quote_disabled = self
            .state
            .bsky_post_overlay(pid)
            .is_some_and(|ov| ov.postgate.embedding_disabled);
        let pid_repost = pid.to_string();
        let pid_quote = pid.to_string();
        let hover_bg = rgb(bsky.bg_contrast_25);

        self.bsky_popover_card("bsky-repost-quote-menu", 240.0)
            .child(
                div()
                    .id("bsky-repost-action")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(bsky.fs(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if already_reposted {
                        bsky.positive_500
                    } else {
                        bsky.text
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            this.repost_post(pid_repost.clone(), cx);
                        }),
                    )
                    .child(if already_reposted {
                        tr_str(lang, "取消转发", "Undo repost")
                    } else {
                        tr_str(lang, "转发", "Repost")
                    }),
            )
            .child(
                div()
                    .id("bsky-quote-action")
                    .when(!quote_disabled, |el| el.cursor_pointer().hover(move |s| s.bg(hover_bg)))
                    .when(quote_disabled, |el| el.opacity(0.55))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .text_size(bsky.fs(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if quote_disabled {
                                this.emit_action(
                                    CommunityWorkspaceAction::ShowToast {
                                        text: "Quote posts disabled by author".to_string(),
                                        is_error: true,
                                    },
                                    cx,
                                );
                                return;
                            }
                            this.state.active_popover = None;
                            if let Some(origin) = this.state.find_post(&pid_quote).cloned() {
                                this.open_composer_quote(origin, cx);
                            }
                        }),
                    )
                    .child(if quote_disabled {
                        tr_str(lang, "作者已禁用引用", "Quote posts disabled")
                    } else {
                        tr_str(lang, "引用帖子", "Quote post")
                    }),
            )
            .into_any_element()
    }

    fn render_bsky_share_popover(&self, pid: &str, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        let post = self.state.find_post(pid).cloned();
        let ov = self.state.bsky_post_overlay(pid);
        let at_uri = ov
            .map(|o| o.at_uri.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("at://did:plc:community/app.bsky.feed.post/{pid}"));
        let author_did = ov
            .map(|o| o.author_did.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                post.as_ref()
                    .map(|p| format!("did:plc:{}", p.author_actor_id))
                    .unwrap_or_else(|| "did:plc:unknown".to_string())
            });
        let pwi_blocked = ov.is_some_and(|o| o.author_no_unauthenticated);
        let summary = post
            .as_ref()
            .map(|p| format!("@{}: {}", p.author_handle, p.body.chars().take(120).collect::<String>()))
            .unwrap_or_else(|| at_uri.clone());
        let pid_chat = pid.to_string();
        let uri_copy = at_uri.clone();
        let did_copy = author_did.clone();
        let hover_bg = rgb(bsky.bg_contrast_25);

        self.bsky_popover_card("bsky-share-menu", 280.0)
            .child(
                div()
                    .id("bsky-share-to-chat")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(bsky.fs(13.1))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.primary_500))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            this.emit_action(
                                CommunityWorkspaceAction::SharePostToChat {
                                    post_id: pid_chat.clone(),
                                    summary: summary.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, "发送到 Fabushi 聊天", "Send to Fabushi Chat")),
            )
            .child(
                div()
                    .id("bsky-copy-at-uri")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            if pwi_blocked {
                                this.emit_action(
                                    CommunityWorkspaceAction::ShowToast {
                                        text: "Post is opt-out of external embeds (!no-unauthenticated)"
                                            .to_string(),
                                        is_error: true,
                                    },
                                    cx,
                                );
                                return;
                            }
                            cx.write_to_clipboard(ClipboardItem::new_string(uri_copy.clone()));
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: format!("Copied {uri_copy}"),
                                    is_error: false,
                                },
                                cx,
                            );
                        }),
                    )
                    .child(format!("Copy at:// URI")),
            )
            .child(
                div()
                    .id("bsky-copy-author-did")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            cx.write_to_clipboard(ClipboardItem::new_string(did_copy.clone()));
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: format!("Copied {did_copy}"),
                                    is_error: false,
                                },
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, "复制创作者 DID", "Copy author DID")),
            )
            .into_any_element()
    }

    fn render_bsky_more_menu_popover(&self, pid: &str, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        let hover_bg = rgb(bsky.bg_contrast_25);
        let post = self.state.find_post(pid).cloned();
        let is_author = post
            .as_ref()
            .is_some_and(|p| self.is_viewer_owned_actor(&p.author_actor_id));
        let pid_s = pid.to_string();
        let body_text = post.as_ref().map(|p| p.body.clone()).unwrap_or_default();
        let post_author_id = post.as_ref().map(|p| p.author_actor_id.clone());
        let post_comm_slug = post.as_ref().and_then(|p| p.community_slug.clone());

        let items: [(&'static str, &'static str, &'static str, bool); 14] = [
            ("pin", "置顶到主页", "Pin to profile", is_author),
            ("translate", "内联翻译", "Translate", true),
            ("copy", "复制帖子正文", "Copy post text", true),
            ("more", "多看类似内容", "Show more like this", true),
            ("less", "少看类似内容", "Show less like this", true),
            ("mute-thread", "静音该串贴", "Mute thread", true),
            ("mute-words", "静音关键词与标签", "Mute words & tags", true),
            ("hide-me", "对我隐藏此帖", "Hide post for me", true),
            ("hide-reply", "对所有人隐藏回复", "Hide reply for everyone", is_author),
            ("detach-quote", "解绑引用", "Detach quote", true),
            ("mute-acct", "静音该账户", "Mute account", !is_author),
            ("block-acct", "拉黑该账户", "Block account", !is_author),
            ("report", "举报帖子", "Report post", true),
            ("delete", "删除帖子", "Delete post", is_author),
        ];

        let mut card = self.bsky_popover_card("bsky-post-more-menu", 268.0).max_h(px(420.0)).overflow_y_scroll();
        for (action_key, zh, en, enabled) in items {
            let pid_act = pid_s.clone();
            let text_act = body_text.clone();
            let author_act = post_author_id.clone();
            let comm_act = post_comm_slug.clone();
            let is_danger = matches!(action_key, "block-acct" | "report" | "delete");
            card = card.child(
                div()
                    .id(SharedString::from(format!("bsky-more-{action_key}")))
                    .when(enabled, |el| el.cursor_pointer().hover(move |s| s.bg(hover_bg)))
                    .when(!enabled, |el| el.opacity(0.45))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(if is_danger {
                        bsky.negative_500
                    } else {
                        bsky.text_contrast_high
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !enabled {
                                return;
                            }
                            this.state.active_popover = None;
                            match action_key {
                                "pin" => {
                                    let ov = this.state.bsky_post_overlay_mut(&pid_act);
                                    ov.is_pinned = !ov.is_pinned;
                                }
                                "translate" => {
                                    let ov = this.state.bsky_post_overlay_mut(&pid_act);
                                    if ov.inline_translation.is_none() {
                                        ov.inline_translation = Some(format!("[Translated] {text_act}"));
                                    }
                                    ov.translation_visible = !ov.translation_visible;
                                }
                                "copy" => {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text_act.clone()));
                                    this.emit_action(
                                        CommunityWorkspaceAction::ShowToast {
                                            text: "Copied post text".to_string(),
                                            is_error: false,
                                        },
                                        cx,
                                    );
                                }
                                "more" => this.record_signal(
                                    pid_act.clone(),
                                    EngagementSignalKind::ShowMore,
                                    author_act.clone(),
                                    comm_act.clone(),
                                    cx,
                                ),
                                "less" => this.record_signal(
                                    pid_act.clone(),
                                    EngagementSignalKind::NotInterested,
                                    author_act.clone(),
                                    comm_act.clone(),
                                    cx,
                                ),
                                "mute-thread" => {
                                    this.state.bsky_muted_threads.insert(pid_act.clone());
                                }
                                "hide-me" => {
                                    this.record_signal(
                                        pid_act.clone(),
                                        EngagementSignalKind::HidePost,
                                        author_act.clone(),
                                        comm_act.clone(),
                                        cx,
                                    );
                                }
                                "hide-reply" => {
                                    this.state.bsky_thread_hidden_reply_ids.insert(pid_act.clone());
                                }
                                "delete" => {
                                    this.state.active_popover =
                                        Some(CommunityPopover::DeletePostConfirm(pid_act.clone()));
                                }
                                "report" => {
                                    let title_preview: String =
                                        text_act.trim().chars().take(60).collect();
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenContentReportModal {
                                            domain: gpui_telegram_proto::moderation_contracts::ModerationContentDomain::CommunityPost,
                                            target_id: pid_act.clone(),
                                            target_title: title_preview,
                                        },
                                        cx,
                                    );
                                }
                                _ => {
                                    this.emit_action(
                                        CommunityWorkspaceAction::ShowToast {
                                            text: format!("{en} applied"),
                                            is_error: false,
                                        },
                                        cx,
                                    );
                                }
                            }
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, zh, en)),
            );
        }
        card.into_any_element()
    }

    fn render_bsky_moderation_details_popover(
        &self,
        label_val: &str,
        labeler: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        self.bsky_popover_card("bsky-mod-details-popover", 310.0)
            .child(
                div()
                    .text_size(bsky.fs(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child(tr_str(lang, "审核标签详情 (Ozone)", "Moderation Label Details")),
            )
            .child(
                div()
                    .text_size(bsky.fs(13.1))
                    .text_color(rgb(bsky.text_contrast_high))
                    .child(format!("Label: {label_val} · Source: {labeler}")),
            )
            .child(
                div()
                    .id("bsky-mod-details-close")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .py(px(6.0))
                    .rounded_full()
                    .bg(rgb(bsky.primary_500))
                    .text_center()
                    .text_size(bsky.fs(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "知道了", "Close")),
            )
            .into_any_element()
    }

    fn render_bsky_bot_badge_info_popover(&self, actor_id: &str, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        self.bsky_popover_card("bsky-bot-badge-info", 300.0)
            .child(
                div()
                    .text_size(bsky.fs(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child(tr_str(lang, "自动化 AI Bot 账户", "Automated AI Bot Account")),
            )
            .child(
                div()
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(format!(
                        "Actor {actor_id} declares the ATProto `bot` self-label and participates as a first-class citizen."
                    )),
            )
            .child(
                div()
                    .id("bsky-bot-badge-close")
                    .cursor_pointer()
                    .py(px(6.0))
                    .rounded_full()
                    .bg(rgb(bsky.primary_500))
                    .text_center()
                    .text_size(bsky.fs(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "关闭", "Done")),
            )
            .into_any_element()
    }

    fn render_bsky_composer_threadgate_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        let cur_mode = self.state.composer.bsky.threadgate_mode.clone();
        let disable_quotes = self.state.composer.bsky.disable_quotes;
        let opts = [
            ("everybody", tr_str(lang, "所有人均可回复", "Everybody"), BskyThreadgateMode::Everybody),
            ("nobody", tr_str(lang, "禁止任何人回复", "Nobody"), BskyThreadgateMode::Nobody),
            (
                "mentioned",
                tr_str(lang, "仅 @提及的用户", "Mentioned users"),
                BskyThreadgateMode::Custom {
                    mentioned: true,
                    followers: false,
                    following: false,
                    list_uris: Vec::new(),
                },
            ),
            (
                "followers",
                tr_str(lang, "仅关注你的人", "Your followers"),
                BskyThreadgateMode::Custom {
                    mentioned: false,
                    followers: true,
                    following: false,
                    list_uris: Vec::new(),
                },
            ),
            (
                "following",
                tr_str(lang, "仅你关注的人", "Users you follow"),
                BskyThreadgateMode::Custom {
                    mentioned: false,
                    followers: false,
                    following: true,
                    list_uris: Vec::new(),
                },
            ),
        ];

        self.bsky_popover_card("bsky-threadgate-modal", 308.0)
            .child(
                div()
                    .text_size(bsky.fs(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child(tr_str(lang, "互动权限设置 (Threadgate & Postgate)", "Post interaction settings")),
            )
            .children(opts.into_iter().map(|(sfx, label, mode)| {
                let active = cur_mode == mode;
                div()
                    .id(SharedString::from(format!("bsky-tg-{sfx}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if active { rgb(bsky.primary_50) } else { rgb(bsky.bg_contrast_25) })
                    .text_size(bsky.fs(12.5))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(rgb(if active { bsky.primary_500 } else { bsky.text_contrast_high }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.composer.bsky.threadgate_mode = mode.clone();
                            cx.notify();
                        }),
                    )
                    .child(label)
            }))
            .child(
                div()
                    .id("bsky-pg-toggle-quotes")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if disable_quotes { rgb(bsky.primary_50) } else { rgb(bsky.bg_contrast_25) })
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.composer.bsky.disable_quotes =
                                !this.state.composer.bsky.disable_quotes;
                            cx.notify();
                        }),
                    )
                    .child(if disable_quotes {
                        tr_str(lang, "✓ 已禁止引用帖子 (Postgate)", "✓ Quote posts disabled")
                    } else {
                        tr_str(lang, "允许引用帖子 (Postgate)", "Allow quote posts")
                    }),
            )
            .into_any_element()
    }

    fn render_bsky_composer_labels_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let lang = self.language_id.as_str();
        let active_labels = self.state.composer.bsky.self_labels.clone();
        let choices = [
            ("sexual", "Suggestive (sexual)"),
            ("nudity", "Nudity (nudity)"),
            ("porn", "Adult Content (porn)"),
            ("graphic-media", "Graphic Media (graphic-media)"),
        ];

        self.bsky_popover_card("bsky-self-labels-modal", 290.0)
            .child(
                div()
                    .text_size(bsky.fs(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child(tr_str(lang, "内容自标标签 (Self-Labels)", "Add content labels")),
            )
            .children(choices.into_iter().map(|(val, label)| {
                let checked = active_labels.contains(val);
                let v = val.to_string();
                div()
                    .id(SharedString::from(format!("bsky-self-lbl-{val}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if checked { rgb(bsky.primary_50) } else { rgb(bsky.bg_contrast_25) })
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(if checked { bsky.primary_500 } else { bsky.text_contrast_high }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.state.composer.bsky.self_labels.remove(&v) {
                                this.state.composer.bsky.self_labels.insert(v.clone());
                            }
                            cx.notify();
                        }),
                    )
                    .child(if checked {
                        format!("✓ {label}")
                    } else {
                        label.to_string()
                    })
            }))
            .into_any_element()
    }

    fn render_bsky_composer_language_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let cur = self.state.composer.bsky.langs.clone();
        let langs = [("en", "English"), ("zh", "中文"), ("ja", "日本語"), ("es", "Español")];
        self.bsky_popover_card("bsky-lang-picker", 240.0)
            .children(langs.into_iter().map(|(code, name)| {
                let active = cur.iter().any(|l| l == code);
                let c = code.to_string();
                div()
                    .id(SharedString::from(format!("bsky-lang-{code}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if active { rgb(bsky.primary_50) } else { rgb(bsky.bg_contrast_25) })
                    .text_size(bsky.fs(12.5))
                    .text_color(rgb(if active { bsky.primary_500 } else { bsky.text_contrast_high }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.composer.bsky.langs = vec![c.clone()];
                            this.state.active_popover = None;
                            cx.notify();
                        }),
                    )
                    .child(name)
            }))
            .into_any_element()
    }

    fn render_bsky_link_warning_popover(
        &self,
        url: &str,
        display_text: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bsky = self.bsky_palette();
        let open_url = url.to_string();
        self.bsky_popover_card("bsky-link-warning", 320.0)
            .child(
                div()
                    .text_size(bsky.fs(14.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.negative_500))
                    .child("External Link Warning"),
            )
            .child(
                div()
                    .text_size(bsky.fs(12.0))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(format!("Text \"{display_text}\" links to: {url}")),
            )
            .child(
                div()
                    .id("bsky-link-warning-open")
                    .cursor_pointer()
                    .py(px(6.0))
                    .rounded_full()
                    .bg(rgb(bsky.primary_500))
                    .text_center()
                    .text_size(bsky.fs(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            this.emit_action(
                                CommunityWorkspaceAction::OpenExternalUrl(open_url.clone()),
                                cx,
                            );
                        }),
                    )
                    .child("Continue to link"),
            )
            .into_any_element()
    }

    fn render_bsky_delete_confirm_popover(&self, pid: &str, cx: &mut Context<Self>) -> AnyElement {
        let bsky = self.bsky_palette();
        let pid_del = pid.to_string();
        self.bsky_popover_card("bsky-delete-confirm", 280.0)
            .child(
                div()
                    .text_size(bsky.fs(14.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bsky.text))
                    .child("Delete this post?"),
            )
            .child(
                div()
                    .id("bsky-delete-confirm-btn")
                    .cursor_pointer()
                    .py(px(7.0))
                    .rounded_full()
                    .bg(rgb(bsky.negative_500))
                    .text_center()
                    .text_size(bsky.fs(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            let go_back = matches!(this.state.route, CommunityRoute::PostDetail(_));
                            this.delete_post_action(pid_del.clone(), go_back, cx);
                        }),
                    )
                    .child("Delete"),
            )
            .into_any_element()
    }
}

impl CommunityWorkspace {
    fn render_route_content(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.state.route {
            CommunityRoute::Feed => render_feed_view(self, cx),
            CommunityRoute::CustomFeed { uri, display_name } => {
                render_bsky_custom_feed_view(self, uri, display_name, cx)
            }
            CommunityRoute::StarterPack(uri) => render_bsky_starter_pack_view(self, uri, cx),
            CommunityRoute::PostDetail(_) => render_post_detail_view(self, cx),
            CommunityRoute::CommunityPage(slug) => render_community_page_view(self, slug, cx),
            CommunityRoute::ActorProfile(handle) => render_actor_profile_view(self, handle, cx),
            CommunityRoute::Explore { .. } | CommunityRoute::Hashtag(_) => {
                render_explore_search_view(self, cx)
            }
            CommunityRoute::Notifications => render_notifications_view(self, cx),
            CommunityRoute::BookmarksLists
            | CommunityRoute::FeedsDirectory
            | CommunityRoute::SavedFeeds
            | CommunityRoute::Lists
            | CommunityRoute::Bookmarks => render_bookmarks_lists_view(self, cx),
            CommunityRoute::ModQueue(_)
            | CommunityRoute::ModerationSettings
            | CommunityRoute::OzoneConsole => render_mod_queue_view(self, cx),
            CommunityRoute::BotStudio | CommunityRoute::AtprotoSettings => {
                render_bot_studio_view(self, cx)
            }
        }
    }

    fn render_active_modal_overlay(
        &self,
        modal: CommunityModal,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match modal {
            CommunityModal::Composer => render_composer_modal(self, cx),
            CommunityModal::CreateCommunity => render_create_community_modal(self, cx),
            CommunityModal::EditProfile => render_edit_profile_modal(self, cx),
            CommunityModal::CantSubscribePrompt => render_cant_subscribe_prompt_modal(self, cx),
            CommunityModal::AdvancedSearch => render_advanced_search_modal(self, cx),
            CommunityModal::CustomFeedRegister => render_custom_feed_register_modal(self, cx),
            CommunityModal::StarterPackWizard => render_starter_pack_wizard_modal(self, cx),
            CommunityModal::ReportDialog => render_bsky_report_dialog_modal(self, cx),
        }
    }

    fn render_active_popover_overlay(
        &self,
        pop: &CommunityPopover,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = match pop {
            CommunityPopover::IdentitySwitcher => render_identity_switcher_popover(self, cx),
            CommunityPopover::AlgoTuner => render_algo_tuner_popover(self, cx),
            CommunityPopover::ExplainPost(pid) => render_explain_popover(self, pid, cx),
            CommunityPopover::AwardPost(pid) => render_award_popover(self, pid, cx),
            CommunityPopover::QuickPostCommunityPicker => {
                render_quick_post_community_picker_popover(self, cx)
            }
            CommunityPopover::QuotePost(pid) => render_quote_popover(self, pid, cx),
            CommunityPopover::AwardComment(cid) => render_comment_award_popover(self, cid, cx),
            CommunityPopover::SummonBotPicker(pid) => render_summon_bot_picker_popover(self, pid, cx),
            CommunityPopover::RepostQuoteMenu(pid) => self.render_bsky_repost_quote_popover(pid, cx),
            CommunityPopover::PostShareMenu(pid) => self.render_bsky_share_popover(pid, cx),
            CommunityPopover::PostMoreMenu(pid) => self.render_bsky_more_menu_popover(pid, cx),
            CommunityPopover::ModerationDetails {
                post_id: _,
                label_val,
                labeler,
            } => self.render_bsky_moderation_details_popover(label_val, labeler, cx),
            CommunityPopover::BotBadgeInfo(aid) => self.render_bsky_bot_badge_info_popover(aid, cx),
            CommunityPopover::ComposerThreadgateModal => {
                self.render_bsky_composer_threadgate_popover(cx)
            }
            CommunityPopover::ComposerLabelsModal => self.render_bsky_composer_labels_popover(cx),
            CommunityPopover::ComposerLanguagePicker => {
                self.render_bsky_composer_language_popover(cx)
            }
            CommunityPopover::LinkWarning { url, display_text } => {
                self.render_bsky_link_warning_popover(url, display_text, cx)
            }
            CommunityPopover::DeletePostConfirm(pid) => {
                self.render_bsky_delete_confirm_popover(pid, cx)
            }
        };

        div()
            .id("community-popover-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.24))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.state.active_popover = None;
                    if matches!(
                        this.state.active_input,
                        ActiveCommunityInput::QuotePostNote
                            | ActiveCommunityInput::DetailSummonPrompt
                    ) {
                        this.state.blur_input();
                    }
                    cx.notify();
                }),
            )
            .child(content)
            .into_any_element()
    }

    pub fn set_detail_comment_sort(&mut self, sort: CommentSort, cx: &mut Context<Self>) {
        if self.state.detail_comment_sort != sort {
            self.state.detail_comment_sort = sort;
            self.state.detail_comment_more_cursors.clear();
            if let CommunityRoute::PostDetail(pid) = self.state.route.clone() {
                self.load_post_detail(pid, cx);
            }
        }
    }

    // -------------------------------------------------------------------------
    // Local Autonomous Editorial Feed (`动态`) Bridge & Actions
    // -------------------------------------------------------------------------

    /// Attaches the local `FabushiFeedService` from `FabushiLocalHarness`, configures its Tokio
    /// runtime handle for autonomous/brief-edit background generation, loads the initial snapshot,
    /// and subscribes silently to real-time `FeedEvent` broadcasts.
    pub fn attach_feed_service(
        &mut self,
        service: Arc<FabushiFeedService>,
        cx: &mut Context<Self>,
    ) {
        let rt_handle = self.facade.runtime_handle().clone();
        service.set_runtime_handle(rt_handle.clone());
        self.feed_service = Some(Arc::clone(&service));
        self.sync_community_snapshot_into_feed_service();
        self.refresh_editorial_feed(cx);

        let mut rx = service.subscribe_events();
        self.feed_event_sub_gen = self.feed_event_sub_gen.wrapping_add(1);
        let my_gen = self.feed_event_sub_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let recv_pair = run_on_community_tokio(&rt_handle, async move {
                    let ev = rx.recv().await;
                    (rx, ev)
                })
                .await;
                let Ok((next_rx, recv_res)) = recv_pair else {
                    break;
                };
                rx = next_rx;
                match recv_res {
                    Ok(ev) => {
                        let keep_going = weak
                            .update(app, |this, cx| {
                                if this.feed_event_sub_gen != my_gen {
                                    return false;
                                }
                                this.apply_feed_event(ev, cx);
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let keep_going = weak
                            .update(app, |this, cx| {
                                if this.feed_event_sub_gen != my_gen {
                                    return false;
                                }
                                this.refresh_editorial_feed(cx);
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn apply_feed_event(&mut self, ev: FeedEvent, cx: &mut Context<Self>) {
        match ev {
            FeedEvent::GenerationStarted { .. } => {
                self.state.editorial.is_generating = true;
                self.state.editorial.generation_stage =
                    Some(FeedGenerationStage::GatheringContext);
                self.state.editorial.provider_unavailable_reason = None;
                self.state.editorial.status_notice = None;
                cx.notify();
            }
            FeedEvent::GenerationProgress { stage, .. } => {
                self.state.editorial.is_generating = true;
                self.state.editorial.generation_stage = Some(stage);
                cx.notify();
            }
            FeedEvent::GenerationFailed {
                unavailable,
                message,
                ..
            } => {
                self.refresh_editorial_feed(cx);
                self.state.editorial.is_generating = false;
                self.state.editorial.generation_stage = None;
                if unavailable {
                    self.state.editorial.provider_unavailable_reason = Some(message);
                } else {
                    self.state.editorial.status_notice = Some((message, true));
                }
                cx.notify();
            }
            FeedEvent::PostsChanged { .. } | FeedEvent::PostDismissed { .. } => {
                self.refresh_editorial_feed(cx);
                if !self.state.editorial.is_generating
                    && matches!(self.state.editorial.status_notice, Some((_, false)))
                {
                    self.state.editorial.status_notice = None;
                    cx.notify();
                }
            }
            FeedEvent::BriefUpdated { .. }
            | FeedEvent::TasteUpdated { .. }
            | FeedEvent::ScheduleUpdated { .. } => {
                self.refresh_editorial_feed(cx);
            }
        }
    }

    /// Reloads the ranked editorial feed, brief, taste profile, local schedule, and personalized
    /// (or chronological) Social Moments posts, recommendation reasons, brief & actor profiles
    /// from `FabushiFeedService`.
    pub fn refresh_editorial_feed(&mut self, cx: &mut Context<Self>) {
        let Some(svc) = self.feed_service.clone() else {
            return;
        };
        let is_zh = self.language_id.starts_with("zh");
        let rank_mode = self.state.moments.rank_mode;
        let mut changed = false;
        if let Ok(snap) = svc.snapshot(120) {
            self.apply_feed_snapshot(snap);
            changed = true;
        }
        if let Ok(ranked_moments) = svc.list_moments_ranked(
            MomentsListFilter {
                author_id: None,
                author_bot_id: None,
                include_editorial: true,
                limit: 150,
            },
            rank_mode,
        ) {
            let mut posts = Vec::with_capacity(ranked_moments.len());
            let mut reasons = std::collections::HashMap::with_capacity(ranked_moments.len());
            let mut scores = std::collections::HashMap::with_capacity(ranked_moments.len());
            let mut visible_ids = Vec::with_capacity(12);
            for item in ranked_moments {
                let reason_text = if is_zh {
                    item.reason.label_zh
                } else {
                    item.reason.label_en
                };
                if !reason_text.trim().is_empty() {
                    reasons.insert(item.post.id.clone(), reason_text);
                }
                scores.insert(item.post.id.clone(), item.score);
                if visible_ids.len() < 12 {
                    visible_ids.push(item.post.id.clone());
                }
                posts.push(item.post);
            }
            self.state.moments.posts = posts;
            self.state.moments.recommendation_reasons = reasons;
            self.state.moments.recommendation_scores = scores;
            if !self.state.editorial.legacy_community_mode {
                self.record_visible_moment_impressions(visible_ids);
            }
            changed = true;
        }
        if let Ok(brief) = svc.get_recommendation_brief() {
            self.state.moments.recommendation_brief = Some(brief);
            changed = true;
        }
        if let Ok(profiles) = svc.list_moment_profiles() {
            self.state.moments.profiles = profiles
                .into_iter()
                .map(|p| (p.actor_id.clone(), p))
                .collect();
            changed = true;
        }
        if self.refresh_butler_status_fields() {
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Attaches the Layer-1 [`fabushi_harness::FabushiProactiveService`] so the Moments header,
    /// empty state, and 1-tap butler feedback buttons stay synced with live agenda & budget state.
    pub fn attach_proactive_service(
        &mut self,
        service: Arc<fabushi_harness::FabushiProactiveService>,
        cx: &mut Context<Self>,
    ) {
        self.proactive_service = Some(service);
        self.refresh_butler_status(cx);
    }

    pub fn refresh_butler_status(&mut self, cx: &mut Context<Self>) {
        if self.refresh_butler_status_fields() {
            cx.notify();
        }
    }

    fn refresh_butler_status_fields(&mut self) -> bool {
        let Some(ref proactive) = self.proactive_service else {
            return false;
        };
        let is_zh = self.language_id.starts_with("zh");
        let active_id = self.state.moments.active_identity(is_zh);
        let bot_key = active_id
            .bot_id
            .filter(|&id| id > 0)
            .map(|id| id.to_string())
            .unwrap_or_else(|| "777000".to_string());
        let policy = proactive.get_policy(&bot_key);
        let budget = proactive.get_budget_snapshot(&bot_key).ok();
        let all_active = proactive.list_commitments(None, false, 64).unwrap_or_default();
        let active_commitments = all_active.len().min(u32::MAX as usize) as u32;
        let waiting_user_commitments = all_active
            .iter()
            .filter(|c| c.status == fabushi_harness::CommitmentStatus::WaitingUser)
            .count()
            .min(u32::MAX as usize) as u32;

        let quiet_window_label = format!(
            "{:02}:00–{:02}:00",
            policy.quiet_hours_start_hour, policy.quiet_hours_end_hour
        );
        let prev_organizing = self.state.moments.butler_status.is_organizing;
        let prev_note = self.state.moments.butler_status.last_status_note.clone();
        let next = super::moments_state::MomentsButlerStatusSummary {
            active_commitments,
            waiting_user_commitments,
            moments_today: budget.as_ref().map(|b| b.moments_used).unwrap_or(0),
            moments_cap: budget
                .as_ref()
                .map(|b| b.moments_cap)
                .unwrap_or(policy.daily_moment_cap),
            quiet_hours_active: budget.as_ref().is_some_and(|b| b.quiet_hours_active),
            quiet_window_label,
            proactive_enabled: policy.proactive_enabled,
            is_organizing: prev_organizing,
            last_status_note: prev_note,
        };
        if self.state.moments.butler_status != next {
            self.state.moments.butler_status = next;
            true
        } else {
            false
        }
    }

    /// Pulls local `CommunityStore::export_viewer_interest_snapshot` into `FabushiFeedService`
    /// so offline/local bots immediately reflect Community likes, tags, mutes, and signals.
    /// Fingerprinted on semantic snapshot fields so repeated calls never double-count affinities.
    fn sync_community_snapshot_into_feed_service(&mut self) {
        let Some(ref svc) = self.feed_service else {
            return;
        };
        let viewer_id = self
            .facade
            .active_actor_id()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let s = self.state.active_actor_id.trim();
                (!s.is_empty()).then(|| s.to_string())
            });
        let Some(viewer_actor_id) = viewer_id else {
            return;
        };
        let Ok(snap) = self
            .facade
            .local_runtime()
            .store()
            .export_viewer_interest_snapshot(&viewer_actor_id, 24)
        else {
            return;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut signals = Vec::new();
        for tag in snap.positive_tags.into_iter().take(12) {
            if tag.decayed_score > 0.1 {
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::CommunityAffinity,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: tag.key.clone(),
                    topics: vec![tag.key],
                    weight_override: Some((tag.decayed_score as f32 / 3.0).clamp(0.4, 1.8)),
                    is_autonomous_post: false,
                    occurred_at_ms: tag.last_interacted_ms.max(now_ms - 86_400_000),
                });
            }
        }
        for tag in snap.negative_tags.into_iter().take(10) {
            if tag.decayed_score < -0.1 {
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::NotInterested,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: tag.key.clone(),
                    topics: vec![tag.key],
                    weight_override: Some((tag.decayed_score.abs() as f32 / 3.0).clamp(0.4, 1.8)),
                    is_autonomous_post: false,
                    occurred_at_ms: tag.last_interacted_ms.max(now_ms - 86_400_000),
                });
            }
        }
        for kw in snap.muted_keywords.into_iter().take(12) {
            signals.push(UserContentSignal {
                kind: UserContentSignalKind::MuteTopic,
                post_id: None,
                author_id: None,
                archetype: None,
                text: kw.clone(),
                topics: vec![kw],
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: now_ms,
            });
        }
        for author in snap.muted_or_blocked_authors.into_iter().take(12) {
            signals.push(UserContentSignal {
                kind: UserContentSignalKind::MuteAuthor,
                post_id: None,
                author_id: Some(author),
                archetype: None,
                text: String::new(),
                topics: Vec::new(),
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: now_ms,
            });
        }
        if signals.is_empty() {
            return;
        }
        let fp = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            viewer_actor_id.hash(&mut h);
            for sig in &signals {
                std::mem::discriminant(&sig.kind).hash(&mut h);
                sig.author_id.hash(&mut h);
                sig.text.hash(&mut h);
                sig.topics.hash(&mut h);
                sig.weight_override
                    .map(|w| (w * 100.0).round() as i32)
                    .hash(&mut h);
            }
            h.finish()
        };
        if self.state.moments.last_community_snapshot_fp == Some(fp) {
            return;
        }
        self.state.moments.last_community_snapshot_fp = Some(fp);
        let _ = svc.ingest_profile_signals(&signals);
    }

    /// Mirrors an interactive Community action into local `FabushiFeedService::UserInterestProfile`.
    fn mirror_community_post_signal(
        &self,
        post_id: &str,
        kind: UserContentSignalKind,
        author_fallback: Option<&str>,
        community_fallback: Option<&str>,
    ) {
        let Some(ref svc) = self.feed_service else {
            return;
        };
        let post_opt = self.state.find_post(post_id);
        let mut text = String::new();
        let mut topics = Vec::new();
        let mut author_id = author_fallback
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if let Some(p) = post_opt {
            if let Some(ref title) = p.title {
                text.push_str(title.trim());
                text.push(' ');
            }
            text.push_str(p.body.trim());
            topics.extend(p.tags.iter().cloned());
            if let Some(ref slug) = p.community_slug {
                if !slug.trim().is_empty() {
                    topics.push(slug.clone());
                }
            }
            if author_id.is_none() && !p.author_actor_id.trim().is_empty() {
                author_id = Some(p.author_actor_id.clone());
            }
        } else if let Some(slug) = community_fallback.map(str::trim).filter(|s| !s.is_empty()) {
            topics.push(slug.to_string());
            text.push_str(slug);
        }

        let extracted = extract_interest_topics(&text, &topics, 6);
        if extracted.is_empty() && author_id.is_none() {
            return;
        }
        let sig = UserContentSignal {
            kind,
            post_id: Some(post_id.to_string()),
            author_id,
            archetype: None,
            text,
            topics: extracted,
            weight_override: None,
            is_autonomous_post: false,
            occurred_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        let _ = svc.ingest_profile_signals(&[sig]);
    }

    fn apply_feed_snapshot(&mut self, snap: FeedSnapshot) {
        let ed = &mut self.state.editorial;
        let editing_brief = self.state.active_input == ActiveCommunityInput::EditorialBrief;
        let brief_dirty = ed.brief_is_dirty();

        ed.posts = snap.items.into_iter().map(map_ranked_feed_item).collect();
        ed.brief_saved = snap.brief.brief_text.clone();
        if !editing_brief && !brief_dirty {
            ed.brief_draft = snap.brief.brief_text;
        }
        ed.brief_revision = snap.brief.revision.max(1) as u64;
        ed.taste = EditorialTasteSummary {
            summary_text: snap.taste.summary_text,
            preferred_topics: snap.taste.preferred_topics,
            avoid_topics: snap.taste.avoid_topics,
            activity_score: snap.taste.activity_score,
            updated_at_ms: (snap.taste.updated_at_ms > 0).then_some(snap.taste.updated_at_ms),
        };
        ed.schedule = EditorialScheduleInfo {
            last_run_at_ms: snap.schedule.last_run_at_ms,
            next_run_at_ms: snap.schedule.next_run_at_ms,
            last_window: (!snap.schedule.last_window.trim().is_empty())
                .then_some(snap.schedule.last_window),
            last_status: snap.schedule.last_status.clone(),
            last_error: snap.schedule.last_error.clone(),
            runs_today: snap.schedule.runs_today.max(0) as u32,
        };
        ed.is_generating = snap.is_generating;
        if !ed.is_generating {
            ed.generation_stage = None;
        }
        if snap.schedule.last_status.eq_ignore_ascii_case("unavailable") {
            if ed.provider_unavailable_reason.is_none() {
                ed.provider_unavailable_reason = snap.schedule.last_error;
            }
        } else if snap.schedule.last_status.eq_ignore_ascii_case("ok") {
            ed.provider_unavailable_reason = None;
        }
    }

    /// Sets whether the unified Moments renderer paints in Standalone or DockedSidebar layout.
    pub fn set_editorial_display_mode(
        &mut self,
        mode: EditorialFeedDisplayMode,
        cx: &mut Context<Self>,
    ) {
        if self.state.editorial.display_mode != mode {
            self.state.editorial.display_mode = mode;
            self.state.editorial.open_menu_post_id = None;
            self.state.moments.close_transient_popovers();
            cx.notify();
        }
    }

    /// Renders the WeChat-Moments-style feed tuned for the Messages right sidebar.
    pub fn render_docked_editorial_feed(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_moments_surface(self, EditorialFeedDisplayMode::DockedSidebar, cx)
    }

    /// Renders the WeChat-Moments-style feed for an explicit display mode without requiring `&mut Window`.
    pub fn render_editorial_for_mode(
        &mut self,
        mode: EditorialFeedDisplayMode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_moments_surface(self, mode, cx)
    }

    pub fn editorial_unread_count(&self) -> u32 {
        self.state.editorial.unread_count()
    }

    pub(super) fn toggle_dock_feed_to_messages(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        if self.has_active_editorial_input() {
            self.state.blur_input();
        }
        self.emit_action(CommunityWorkspaceAction::ToggleDockFeedToMessages, cx);
    }

    pub(super) fn toggle_editorial_controls(&mut self, cx: &mut Context<Self>) {
        let next = !self.state.editorial.controls_open;
        self.state.editorial.controls_open = next;
        self.state.editorial.open_menu_post_id = None;
        if next && !self.state.editorial.brief_is_dirty() {
            self.state.editorial.brief_draft = self.state.editorial.brief_saved.clone();
        } else if !next && self.has_active_editorial_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn focus_editorial_input(
        &mut self,
        target: ActiveCommunityInput,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.manual_error = None;
        self.state.editorial.edit_error = None;
        self.state.focus_input(target);
        cx.notify();
    }

    pub(super) fn save_editorial_brief(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.as_str();
        let trimmed = self.state.editorial.brief_draft.trim().to_string();
        if trimmed.is_empty() {
            self.state.editorial.status_notice = Some((
                tr_str(lang, "Brief 提示词不能为空", "Brief cannot be empty").to_string(),
                true,
            ));
            cx.notify();
            return;
        }
        if self.state.active_input == ActiveCommunityInput::EditorialBrief {
            self.state.blur_input();
        }
        let Some(svc) = self.feed_service.clone() else {
            self.state.editorial.brief_saved = trimmed.clone();
            self.state.editorial.brief_draft = trimmed;
            self.state.editorial.provider_unavailable_reason = Some(
                tr_str(
                    lang,
                    "本地动态服务尚未就绪，请先配置可用 AI 模型",
                    "Local feed service is not ready; configure an AI provider first",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };

        match svc.update_brief(&trimmed, "user") {
            Ok(res) => {
                self.state.editorial.brief_saved = res.brief.brief_text.clone();
                self.state.editorial.brief_draft = res.brief.brief_text;
                self.state.editorial.brief_revision = res.brief.revision.max(1) as u64;
                if res.changed {
                    self.state.editorial.provider_unavailable_reason = None;
                    self.state.editorial.is_generating = true;
                    self.state.editorial.generation_stage =
                        Some(FeedGenerationStage::GatheringContext);
                    self.state.editorial.status_notice = Some((
                        tr_str(
                            lang,
                            "Brief 已保存，正在为你生成新动态…",
                            "Brief saved — generating a fresh post…",
                        )
                        .to_string(),
                        false,
                    ));
                    if !res.triggered_generation {
                        self.spawn_editorial_generation(svc, None, FeedTriggerKind::BriefChanged, cx);
                    }
                } else {
                    self.state.editorial.status_notice = Some((
                        tr_str(lang, "Brief 内容未发生变化", "Brief is unchanged").to_string(),
                        false,
                    ));
                }
            }
            Err(err) => {
                self.state.editorial.status_notice = Some((err.to_string(), true));
            }
        }
        cx.notify();
    }

    pub(super) fn reset_editorial_brief_default(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.brief_draft = DEFAULT_EDITORIAL_BRIEF.to_string();
        self.state.editorial.status_notice = None;
        cx.notify();
    }

    pub(super) fn dismiss_editorial_notice(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.status_notice = None;
        self.state.editorial.provider_unavailable_reason = None;
        cx.notify();
    }

    pub(super) fn trigger_editorial_generate_now(&mut self, cx: &mut Context<Self>) {
        let topic = self.state.editorial.topic_prompt_draft.trim().to_string();
        let topic_opt = (!topic.is_empty()).then_some(topic);
        self.state.editorial.topic_prompt_draft.clear();
        if self.state.active_input == ActiveCommunityInput::EditorialTopicPrompt {
            self.state.blur_input();
        }
        self.trigger_editorial_generate_with_topic(topic_opt, cx);
    }

    pub(super) fn trigger_editorial_generate_with_topic(
        &mut self,
        topic_opt: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.state.editorial.is_generating {
            return;
        }
        let lang = self.language_id.as_str();
        let Some(svc) = self.feed_service.clone() else {
            self.state.editorial.provider_unavailable_reason = Some(
                tr_str(
                    lang,
                    "本地动态服务尚未就绪，请先配置可用 AI 模型",
                    "Local feed service is not ready; configure an AI provider first",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        if svc.is_generating() {
            self.state.editorial.is_generating = true;
            if self.state.editorial.generation_stage.is_none() {
                self.state.editorial.generation_stage =
                    Some(FeedGenerationStage::GatheringContext);
            }
            cx.notify();
            return;
        }
        self.state.editorial.is_generating = true;
        self.state.editorial.generation_stage = Some(FeedGenerationStage::GatheringContext);
        self.state.editorial.provider_unavailable_reason = None;
        self.state.editorial.status_notice = None;
        cx.notify();
        self.spawn_editorial_generation(svc, topic_opt, FeedTriggerKind::OnDemand, cx);
    }

    fn spawn_editorial_generation(
        &mut self,
        svc: Arc<FabushiFeedService>,
        topic: Option<String>,
        trigger: FeedTriggerKind,
        cx: &mut Context<Self>,
    ) {
        let rt_handle = self.facade.runtime_handle().clone();
        let is_zh = self.language_id.starts_with("zh");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let outcome = run_on_community_tokio(&rt_handle, async move {
                svc.generate_now(topic, trigger).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                this.refresh_editorial_feed(cx);
                this.state.editorial.is_generating = false;
                this.state.editorial.generation_stage = None;
                match outcome {
                    Ok(Ok(FeedGenerationOutcome::Created { .. })) => {
                        this.state.editorial.provider_unavailable_reason = None;
                        this.state.editorial.status_notice = if this.state.editorial.controls_open {
                            Some((
                                if is_zh {
                                    "已为你生成一条新动态".to_string()
                                } else {
                                    "Generated a new feed post".to_string()
                                },
                                false,
                            ))
                        } else {
                            None
                        };
                    }
                    Ok(Ok(FeedGenerationOutcome::SkippedDuplicate { reason })) => {
                        let friendly = if reason.trim().is_empty() {
                            if is_zh {
                                "暂未发现需要新增的新动态，可点击重试或编辑 Brief 调整关注方向。"
                                    .to_string()
                            } else {
                                "No fresh topic was added — try retrying or updating your Brief."
                                    .to_string()
                            }
                        } else if is_zh {
                            format!("暂未新增动态：{reason}")
                        } else {
                            format!("Skipped generating duplicate post: {reason}")
                        };
                        this.state.editorial.status_notice = Some((friendly, false));
                    }
                    Ok(Err(FeedDriverError::Unavailable(msg))) => {
                        this.state.editorial.provider_unavailable_reason = Some(msg);
                    }
                    Ok(Err(FeedDriverError::Failed(msg))) => {
                        this.state.editorial.status_notice = Some((msg, true));
                    }
                    Err(err) => {
                        this.state.editorial.status_notice = Some((err, true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_editorial_manual_composer(&mut self, cx: &mut Context<Self>) {
        let next = !self.state.editorial.manual_composer_open;
        self.state.editorial.manual_composer_open = next;
        self.state.editorial.manual_error = None;
        if next {
            self.state
                .focus_input(ActiveCommunityInput::EditorialManualTitle);
        } else if matches!(
            self.state.active_input,
            ActiveCommunityInput::EditorialManualTitle
                | ActiveCommunityInput::EditorialManualBody
                | ActiveCommunityInput::EditorialManualLinkUrl
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn submit_editorial_manual_post(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.as_str();
        let title = self.state.editorial.manual_title_draft.trim().to_string();
        let body = self.state.editorial.manual_body_draft.trim().to_string();
        let link_raw = self.state.editorial.manual_link_url_draft.trim().to_string();
        if title.is_empty() || body.is_empty() {
            self.state.editorial.manual_error = Some(
                tr_str(
                    lang,
                    "请填写标题和正文内容",
                    "Please enter both a headline and body",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if !link_raw.is_empty() && !is_safe_http_url(&link_raw) {
            self.state.editorial.manual_error = Some(
                tr_str(
                    lang,
                    "参考链接必须以 http:// 或 https:// 开头",
                    "Reference URL must start with http:// or https://",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(svc) = self.feed_service.clone() else {
            self.state.editorial.manual_error = Some(
                tr_str(lang, "本地动态服务尚未就绪", "Local feed service not ready").to_string(),
            );
            cx.notify();
            return;
        };

        let mut source_links = Vec::new();
        let mut preview_cards = Vec::new();
        if !link_raw.is_empty() {
            let domain = extract_domain_label(&link_raw);
            source_links.push(FeedSourceLink {
                label: domain.clone(),
                url: link_raw.clone(),
                domain: domain.clone(),
            });
            let excerpt: String = body.chars().take(120).collect();
            preview_cards.push(FeedPreviewCard {
                title: title.clone(),
                excerpt,
                url: link_raw,
                site_name: domain.clone(),
                domain,
                image_url: None,
            });
        }
        let action_kind = match self.state.editorial.manual_action_kind {
            EditorialActionKind::Discuss => FeedActionKind::Discuss,
            EditorialActionKind::StartNow => FeedActionKind::StartNow,
        };
        let author_name = self
            .state
            .identities
            .as_ref()
            .and_then(|ids| ids.human_actor.as_ref())
            .map(|h| h.display_name.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "You".to_string());
        let input = CreateFeedPostInput {
            title,
            body,
            icon: Some("📝".to_string()),
            category: Some("manual".to_string()),
            why_shown: Some(
                tr_str(lang, "你手动添加的动态", "Manually added by you").to_string(),
            ),
            source_links,
            preview_cards,
            action_kind,
            action_label: None,
            action_prompt: None,
            deadline_at_ms: None,
            author_name: Some(author_name),
            trigger_kind: Some(FeedTriggerKind::UserCreated),
            manual_rank: None,
            ..Default::default()
        };

        match svc.create_post(input) {
            Ok(_) => {
                self.state.editorial.manual_title_draft.clear();
                self.state.editorial.manual_body_draft.clear();
                self.state.editorial.manual_link_url_draft.clear();
                self.state.editorial.manual_error = None;
                self.state.editorial.manual_composer_open = false;
                self.state.blur_input();
                self.refresh_editorial_feed(cx);
            }
            Err(err) => {
                self.state.editorial.manual_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Synchronizes live Bot profiles (`fabushi_bots` + `my_bots`) from `AppShell` so every post
    /// in "动态" immediately reflects Bot display names, handles, and Plush/custom avatars.
    pub fn set_editorial_bot_profiles(
        &mut self,
        profiles: Vec<EditorialBotProfile>,
        cx: &mut Context<Self>,
    ) {
        if self.state.editorial.bot_profiles != profiles {
            self.state.editorial.bot_profiles = profiles;
            cx.notify();
        }
    }

    pub(super) fn set_editorial_filter(
        &mut self,
        filter: EditorialFeedFilter,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.filter = filter;
        self.state.editorial.open_menu_post_id = None;
        cx.notify();
    }

    pub(super) fn mark_all_editorial_posts_read(&mut self, cx: &mut Context<Self>) {
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.mark_all_read();
            self.refresh_editorial_feed(cx);
        }
    }

    pub(super) fn enter_legacy_community_mode(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.legacy_community_mode = true;
        self.state.editorial.controls_open = false;
        self.state.editorial.open_menu_post_id = None;
        self.state.blur_input();
        cx.notify();
    }

    pub(super) fn exit_legacy_community_mode(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.legacy_community_mode = false;
        self.state.route = CommunityRoute::Feed;
        self.state.route_stack.clear();
        self.state.active_modal = None;
        self.state.active_popover = None;
        self.state.blur_input();
        cx.notify();
    }

    pub(super) fn open_editorial_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.emit_action(CommunityWorkspaceAction::OpenProviderSettings, cx);
    }

    /// Opens either an allowlisted internal `fabushi://` deep-link or a safe public HTTP(S) URL.
    pub(super) fn open_editorial_link(&mut self, url: String, cx: &mut Context<Self>) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.starts_with("fabushi://") {
            if !fabushi_harness::feed::is_allowed_feed_link_url(trimmed) {
                return;
            }
            if trimmed.trim_end_matches('/') == "fabushi://feed/brief" {
                self.state.editorial.controls_open = true;
                self.focus_editorial_input(ActiveCommunityInput::EditorialBrief, cx);
                return;
            }
            self.emit_action(
                CommunityWorkspaceAction::OpenInternalDeepLink {
                    uri: trimmed.to_string(),
                },
                cx,
            );
            return;
        }
        if super::editorial_feed::is_allowed_editorial_link(trimmed) {
            self.emit_action(
                CommunityWorkspaceAction::OpenExternalUrl(trimmed.to_string()),
                cx,
            );
        }
    }

    pub(super) fn open_editorial_author_bot_chat(
        &mut self,
        bot_user_id: i64,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.open_menu_post_id = None;
        if bot_user_id > 0 {
            self.emit_action(
                CommunityWorkspaceAction::OpenDmWithActor {
                    linked_user_id: bot_user_id,
                },
                cx,
            );
        }
    }

    pub(super) fn dismiss_editorial_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.dismiss_post(&post_id);
            self.refresh_editorial_feed(cx);
        } else {
            self.state.editorial.posts.retain(|p| p.id != post_id);
            cx.notify();
        }
    }

    pub(super) fn toggle_editorial_post_like(&mut self, post_id: String, cx: &mut Context<Self>) {
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.toggle_like(&post_id);
            self.refresh_editorial_feed(cx);
        } else if let Some(post) = self
            .state
            .editorial
            .posts
            .iter_mut()
            .find(|p| p.id == post_id)
        {
            post.is_liked = !post.is_liked;
            if post.is_liked {
                post.like_count = post.like_count.saturating_add(1);
            } else {
                post.like_count = post.like_count.saturating_sub(1);
            }
            cx.notify();
        }
    }

    pub(crate) fn toggle_editorial_post_bookmark(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.toggle_bookmark(&post_id);
            self.refresh_editorial_feed(cx);
        } else {
            let mut changed = false;
            if let Some(post) = self
                .state
                .editorial
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_bookmarked = !post.is_bookmarked;
                changed = true;
            }
            if let Some(post) = self
                .state
                .moments
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_bookmarked = !post.is_bookmarked;
                changed = true;
            }
            if changed {
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_editorial_post_repost(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.toggle_repost(&post_id);
            self.refresh_editorial_feed(cx);
        } else {
            let mut changed = false;
            if let Some(post) = self
                .state
                .editorial
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_reposted = !post.is_reposted;
                if post.is_reposted {
                    post.repost_count = post.repost_count.saturating_add(1);
                } else {
                    post.repost_count = post.repost_count.saturating_sub(1);
                }
                changed = true;
            }
            if let Some(post) = self
                .state
                .moments
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_reposted = !post.is_reposted;
                if post.is_reposted {
                    post.repost_count = post.repost_count.saturating_add(1);
                } else {
                    post.repost_count = post.repost_count.saturating_sub(1);
                }
                changed = true;
            }
            if changed {
                cx.notify();
            }
        }
    }

    pub(super) fn share_editorial_post_to_chat(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.open_menu_post_id = None;
        self.state.moments.action_popover_post_id = None;
        let is_zh = self.language_id.starts_with("zh");
        let human_actor = self
            .state
            .identities
            .as_ref()
            .and_then(|ids| ids.human_actor.as_ref());
        let Some(summary) = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .map(|p| {
                let author = super::editorial_feed::resolve_editorial_post_author(
                    p,
                    &self.state.editorial.bot_profiles,
                    human_actor.map(|h| h.display_name.as_str()),
                    human_actor.map(|h| h.handle.as_str()),
                    is_zh,
                );
                let title = p.title.trim();
                let body = p.body.trim();
                if title.is_empty() {
                    format!("【{}】\n{body}", author.display_name)
                } else {
                    format!("【{}】{title}\n{body}", author.display_name)
                }
            })
            .or_else(|| {
                self.state
                    .moments
                    .posts
                    .iter()
                    .find(|p| p.id == post_id)
                    .map(|p| {
                        let author_name = if !p.author_name.trim().is_empty() {
                            p.author_name.trim().to_string()
                        } else {
                            let aid = super::moments_state::effective_post_author_id(p);
                            self.state.moments.resolve_actor(&aid, is_zh).display_name
                        };
                        let title = p.title.trim();
                        let body = p.body.trim();
                        if title.is_empty() {
                            format!("【{author_name}】\n{body}")
                        } else {
                            format!("【{author_name}】{title}\n{body}")
                        }
                    })
            })
        else {
            return;
        };
        self.emit_action(
            CommunityWorkspaceAction::SharePostToChat { post_id, summary },
            cx,
        );
    }

    pub(super) fn toggle_editorial_post_read(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        let currently_read = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .is_some_and(|p| p.is_read);
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.mark_read(&post_id, !currently_read);
            self.refresh_editorial_feed(cx);
        } else if let Some(post) = self
            .state
            .editorial
            .posts
            .iter_mut()
            .find(|p| p.id == post_id)
        {
            post.is_read = !currently_read;
            cx.notify();
        }
    }

    pub(super) fn mark_editorial_post_read(&mut self, post_id: String, cx: &mut Context<Self>) {
        let is_unread = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .map(|p| !p.is_read)
            .or_else(|| {
                self.state
                    .moments
                    .posts
                    .iter()
                    .find(|p| p.id == post_id)
                    .map(|p| !p.is_read)
            })
            .unwrap_or(false);
        if !is_unread {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.mark_read(&post_id, true);
            self.refresh_editorial_feed(cx);
        } else {
            let mut changed = false;
            if let Some(post) = self
                .state
                .editorial
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_read = true;
                changed = true;
            }
            if let Some(post) = self
                .state
                .moments
                .posts
                .iter_mut()
                .find(|p| p.id == post_id)
            {
                post.is_read = true;
                changed = true;
            }
            if changed {
                cx.notify();
            }
        }
    }

    pub(super) fn discuss_editorial_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        let is_zh = self.language_id.starts_with("zh");
        let human_actor = self
            .state
            .identities
            .as_ref()
            .and_then(|ids| ids.human_actor.as_ref());
        let Some((title, excerpt, author_bot_id, target_chat_hint)) = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .map(|p| {
                let snip: String = p.body.chars().take(140).collect();
                let author = super::editorial_feed::resolve_editorial_post_author(
                    p,
                    &self.state.editorial.bot_profiles,
                    human_actor.map(|h| h.display_name.as_str()),
                    human_actor.map(|h| h.handle.as_str()),
                    is_zh,
                );
                (
                    p.title.clone(),
                    snip,
                    author.bot_user_id,
                    p.target_chat_hint.clone(),
                )
            })
            .or_else(|| {
                self.state
                    .moments
                    .posts
                    .iter()
                    .find(|p| p.id == post_id)
                    .map(|p| {
                        let title = if !p.title.trim().is_empty() {
                            p.title.clone()
                        } else if !p.author_name.trim().is_empty() {
                            p.author_name.clone()
                        } else {
                            p.body.chars().take(48).collect()
                        };
                        let snip: String = p.body.chars().take(140).collect();
                        let bot_id = p.author_bot_id.filter(|&id| id > 0).or_else(|| {
                            p.author_id
                                .as_deref()
                                .and_then(super::moments_state::parse_bot_id_from_actor_id)
                        });
                        (title, snip, bot_id, p.target_chat_hint.clone())
                    })
            })
        else {
            return;
        };
        self.record_proactive_feedback_for_post(
            &post_id,
            fabushi_harness::ProactiveFeedbackKind::Accepted,
            None,
        );
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.mark_read(&post_id, true);
            let _ = svc.record_discussion(&post_id, Some(&title));
            self.refresh_editorial_feed(cx);
        } else if let Some(post) = self
            .state
            .editorial
            .posts
            .iter_mut()
            .find(|p| p.id == post_id)
        {
            post.is_read = true;
            post.reply_count = post.reply_count.saturating_add(1);
            cx.notify();
        }
        self.emit_action(
            CommunityWorkspaceAction::DiscussFeedPost {
                post_id,
                title,
                excerpt,
                author_bot_id,
                target_chat_hint,
            },
            cx,
        );
    }

    pub(super) fn start_editorial_post_action(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        let is_zh = self.language_id.starts_with("zh");
        let human_actor = self
            .state
            .identities
            .as_ref()
            .and_then(|ids| ids.human_actor.as_ref());
        let Some((title, prompt, author_bot_id, target_chat_hint)) = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .map(|p| {
                let explicit = p
                    .action_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let prompt = explicit.unwrap_or_else(|| {
                    let snip: String = p.body.chars().take(160).collect();
                    if is_zh {
                        format!("请帮我立即开始处理这条动态：{}\n{}", p.title, snip)
                    } else {
                        format!("Help me start on this feed item: {}\n{}", p.title, snip)
                    }
                });
                let author = super::editorial_feed::resolve_editorial_post_author(
                    p,
                    &self.state.editorial.bot_profiles,
                    human_actor.map(|h| h.display_name.as_str()),
                    human_actor.map(|h| h.handle.as_str()),
                    is_zh,
                );
                (
                    p.title.clone(),
                    prompt,
                    author.bot_user_id,
                    p.target_chat_hint.clone(),
                )
            })
            .or_else(|| {
                self.state
                    .moments
                    .posts
                    .iter()
                    .find(|p| p.id == post_id)
                    .map(|p| {
                        let title = if !p.title.trim().is_empty() {
                            p.title.clone()
                        } else {
                            p.body.chars().take(48).collect()
                        };
                        let explicit = p
                            .action_prompt
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let prompt = explicit.unwrap_or_else(|| {
                            let snip: String = p.body.chars().take(160).collect();
                            if is_zh {
                                format!("请帮我立即开始处理这条动态：{title}\n{snip}")
                            } else {
                                format!("Help me start on this feed item: {title}\n{snip}")
                            }
                        });
                        let bot_id = p.author_bot_id.filter(|&id| id > 0).or_else(|| {
                            p.author_id
                                .as_deref()
                                .and_then(super::moments_state::parse_bot_id_from_actor_id)
                        });
                        (title, prompt, bot_id, p.target_chat_hint.clone())
                    })
            })
        else {
            return;
        };
        self.record_proactive_feedback_for_post(
            &post_id,
            fabushi_harness::ProactiveFeedbackKind::Accepted,
            None,
        );
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.mark_read(&post_id, true);
            let _ = svc.record_action(&post_id, Some(&title));
            self.refresh_editorial_feed(cx);
        } else if let Some(post) = self
            .state
            .editorial
            .posts
            .iter_mut()
            .find(|p| p.id == post_id)
        {
            post.is_read = true;
            post.reply_count = post.reply_count.saturating_add(1);
            cx.notify();
        }
        self.emit_action(
            CommunityWorkspaceAction::StartFeedPostAction {
                post_id,
                title,
                prompt,
                author_bot_id,
                target_chat_hint,
            },
            cx,
        );
    }

    pub(super) fn toggle_editorial_post_menu(&mut self, post_id: String, cx: &mut Context<Self>) {
        if self.state.editorial.open_menu_post_id.as_deref() == Some(post_id.as_str()) {
            self.state.editorial.open_menu_post_id = None;
        } else {
            self.state.editorial.open_menu_post_id = Some(post_id);
        }
        cx.notify();
    }

    pub(super) fn toggle_editorial_post_why_shown(
        &mut self,
        post_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.open_menu_post_id = None;
        if !self.state.editorial.expanded_why_post_ids.remove(&post_id) {
            self.state.editorial.expanded_why_post_ids.insert(post_id);
        }
        cx.notify();
    }

    pub(super) fn begin_edit_editorial_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        let Some(post) = self
            .state
            .editorial
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .cloned()
        else {
            return;
        };
        self.state.editorial.editing_post_id = Some(post_id);
        self.state.editorial.edit_title_draft = post.title;
        self.state.editorial.edit_body_draft = post.body;
        self.state.editorial.edit_why_draft = post.why_shown;
        self.state.editorial.edit_deadline_draft = format_deadline_input_ms(post.deadline_at_ms);
        self.state.editorial.edit_error = None;
        self.state
            .focus_input(ActiveCommunityInput::EditorialEditTitle);
        cx.notify();
    }

    pub(super) fn cancel_edit_editorial_post(&mut self, cx: &mut Context<Self>) {
        self.state.editorial.editing_post_id = None;
        self.state.editorial.edit_error = None;
        if matches!(
            self.state.active_input,
            ActiveCommunityInput::EditorialEditTitle
                | ActiveCommunityInput::EditorialEditBody
                | ActiveCommunityInput::EditorialEditWhyShown
                | ActiveCommunityInput::EditorialEditDeadline
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn save_edit_editorial_post(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.as_str();
        let Some(post_id) = self.state.editorial.editing_post_id.clone() else {
            return;
        };
        let title = self.state.editorial.edit_title_draft.trim().to_string();
        let body = self.state.editorial.edit_body_draft.trim().to_string();
        let why = self.state.editorial.edit_why_draft.trim().to_string();
        if title.is_empty() || body.is_empty() {
            self.state.editorial.edit_error = Some(
                tr_str(lang, "标题和正文不能为空", "Title and body cannot be empty").to_string(),
            );
            cx.notify();
            return;
        }
        let deadline_opt = match parse_deadline_input_ms(&self.state.editorial.edit_deadline_draft)
        {
            Ok(v) => v,
            Err(err) => {
                self.state.editorial.edit_error = Some(err);
                cx.notify();
                return;
            }
        };
        if let Some(svc) = self.feed_service.clone() {
            let patch = UpdateFeedPostPatch {
                title: Some(title),
                body: Some(body),
                why_shown: Some(why),
                deadline_at_ms: Some(deadline_opt),
                ..Default::default()
            };
            match svc.update_post(&post_id, patch) {
                Ok(_) => {
                    self.cancel_edit_editorial_post(cx);
                    self.refresh_editorial_feed(cx);
                }
                Err(err) => {
                    self.state.editorial.edit_error = Some(err.to_string());
                    cx.notify();
                }
            }
        } else {
            self.cancel_edit_editorial_post(cx);
        }
    }

    pub(super) fn move_editorial_post(
        &mut self,
        post_id: String,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        self.state.editorial.open_menu_post_id = None;
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.move_post(&post_id, delta);
            self.refresh_editorial_feed(cx);
        }
    }

    pub(super) fn delete_editorial_post(&mut self, post_id: String, cx: &mut Context<Self>) {
        self.state.editorial.open_menu_post_id = None;
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.delete_post(&post_id, Some("user_deleted"));
            self.refresh_editorial_feed(cx);
        } else {
            self.state.editorial.posts.retain(|p| p.id != post_id);
            cx.notify();
        }
    }

    /// Builds the active Community GPUI element tree for a given window viewport width.
    ///
    /// By default renders the minimalist single-column Editorial Feed (`动态`, `image.png` / `image_3.png`),
    /// while preserving legacy Bluesky/ATProto Community routes when explicitly entered or under route tests.
    pub fn render_for_viewport_width(
        &mut self,
        viewport_width_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Preserve legacy CommunityLayoutMode::resolve verbatim for existing desktop layout tests.
        let layout = CommunityLayoutMode::resolve(viewport_width_px, self.host_sidebar_width_px);
        self.last_layout_mode = layout;

        let bsky_layout =
            BlueskyLayoutSpec::resolve(viewport_width_px, self.host_sidebar_width_px);
        self.state.bsky_last_layout = bsky_layout;

        let showing_legacy_surface = self.state.editorial.legacy_community_mode
            || self.state.route != CommunityRoute::Feed
            || self.state.active_modal.is_some()
            || self.state.active_popover.is_some();

        if !showing_legacy_surface {
            return render_moments_surface(self, self.state.editorial.display_mode, cx);
        }

        let bsky = self.bsky_palette();
        let ob = self.palette.openbot_palette();
        let lang = self.language_id.as_str();
        let is_mobile = bsky_layout.breakpoint == BlueskyBreakpoint::MobileOneCol;
        let show_right = bsky_layout.right_nav_visible
            && !matches!(
                self.state.route,
                CommunityRoute::Explore { .. } | CommunityRoute::Hashtag(_)
            );
        let active_modal = self.state.active_modal;
        let active_popover = self.state.active_popover.clone();
        let show_return_bar = self.state.editorial.legacy_community_mode;
        let center = self.render_route_content(cx);

        div()
            .id("community-workspace-root")
            .relative()
            .flex_1()
            .w_full()
            .min_w(px(0.0))
            .h_full()
            .bg(rgb(bsky.bg))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(show_return_bar, |col| {
                col.child(
                    div()
                        .id("legacy-community-return-bar")
                        .w_full()
                        .h(px(34.0))
                        .px(px(14.0))
                        .flex_shrink_0()
                        .bg(ob.bg_surface())
                        .border_b_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .id("legacy-community-back-to-editorial")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(3.5))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.exit_legacy_community_mode(cx);
                                    }),
                                )
                                .child(tr_str(lang, "← 返回动态", "← Back to Feed")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(tr_str(
                                    lang,
                                    "社区广场 / Bot 工作室",
                                    "Community Hub / Bot Studio",
                                )),
                        ),
                )
            })
            .when(is_mobile, |col| col.child(render_compact_top_nav(self, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("bsky-columns-row")
                            .h_full()
                            .max_w_full()
                            .flex()
                            .when(is_mobile, |row| row.w_full().max_w(px(600.0)))
                            .when(!is_mobile, |row| {
                                row.child(render_left_nav(self, cx))
                            })
                            .child(
                                // Note: Do NOT apply negative `ml(bsky_layout.center_offset_x_px)` here.
                                // Centering the flex row `[left_nav, center, right_rail]` via the parent's
                                // `justify_center()` already positions the narrower 80px LeftNav + 602px Center
                                // + 250px RightNav with the Bluesky optical shift without overlapping LeftNav
                                // or triggering Taffy's negative-margin auto-width collapse on the row container.
                                div()
                                    .id("bsky-center-column")
                                    .h_full()
                                    .when(is_mobile, |c| c.flex_1().min_w(px(0.0)).max_w(px(600.0)))
                                    .when(!is_mobile, |c| {
                                        c.w(px(602.0))
                                            .flex_shrink_0()
                                            .border_l_1()
                                            .border_r_1()
                                            .border_color(rgb(bsky.border_contrast_low))
                                    })
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(center),
                            )
                            .when(show_right, |row| row.child(render_right_rail(self, cx))),
                    ),
            )
            .when_some(active_modal, |root, modal| {
                root.child(self.render_active_modal_overlay(modal, cx))
            })
            .when_some(active_popover, |root, pop| {
                root.child(self.render_active_popover_overlay(&pop, cx))
            })
            .into_any_element()
    }
}

fn map_ranked_feed_item(item: FeedRankedItem) -> EditorialPostItem {
    let p = item.post;
    let is_user_created = p.trigger_kind == FeedTriggerKind::UserCreated;
    EditorialPostItem {
        id: p.id,
        title: p.title,
        body: p.body,
        icon: p.icon,
        category: p.category,
        why_shown: p.why_shown,
        signal_kind: p.signal_kind,
        severity: p.severity,
        icon_kind: p.icon_kind,
        attachment_cards: p.attachment_cards,
        source_origin: p.source_origin,
        dismissed: p.dismissed,
        target_chat_hint: p.target_chat_hint,
        source_links: p
            .source_links
            .into_iter()
            .map(|s| EditorialSourceLink {
                label: s.label,
                url: s.url,
                domain: s.domain,
            })
            .collect(),
        preview_cards: p
            .preview_cards
            .into_iter()
            .map(|c| EditorialPreviewCard {
                site_name: c.site_name,
                tag: None,
                title: c.title,
                excerpt: c.excerpt,
                domain: c.domain,
                url: c.url,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: match p.action_kind {
            FeedActionKind::Discuss => EditorialActionKind::Discuss,
            FeedActionKind::StartNow => EditorialActionKind::StartNow,
        },
        action_label: p.action_label,
        action_prompt: p.action_prompt,
        deadline_at_ms: p.deadline_at_ms,
        is_read: p.is_read,
        is_liked: p.is_liked,
        is_bookmarked: p.is_bookmarked,
        is_reposted: p.is_reposted,
        like_count: p.like_count,
        reply_count: p.reply_count,
        repost_count: p.repost_count,
        author_bot_id: p.author_bot_id,
        author_agent_id: p.author_agent_id,
        author_name: p.author_name,
        author_handle: p.author_handle,
        author_avatar_shape: p.author_avatar_shape,
        author_avatar_color: p.author_avatar_color,
        author_avatar_url: p.author_avatar_url,
        is_user_created,
        manual_rank: p.manual_rank,
        created_at_ms: p.created_at_ms,
        usefulness_score: item.usefulness_score,
        is_recent_bucket: item.is_recent_bucket,
    }
}

impl Render for CommunityWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp_w = f32::from(window.viewport_size().width);
        self.render_for_viewport_width(vp_w, cx)
    }
}

/// Compile-time & runtime verification table covering all 27 `CommunityWorkspace` shell/IME/action
/// bridge methods consumed by `AppShell` (`BSKY-F30`).
pub fn verify_community_shell_bridge_methods() -> usize {
    let m01: fn(
        Arc<TelegramClient>,
        TdesktopThemePalette,
        String,
        &mut Context<CommunityWorkspace>,
    ) -> CommunityWorkspace = CommunityWorkspace::new;
    let m02: fn(&mut CommunityWorkspace, CommunityWorkspaceAction, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::emit_action;
    let m03: fn(&mut CommunityWorkspace) -> Vec<CommunityWorkspaceAction> =
        CommunityWorkspace::take_pending_actions;
    let m04: fn(&mut CommunityWorkspace, TdesktopThemePalette) = CommunityWorkspace::set_palette;
    let m05: fn(&mut CommunityWorkspace, String) = CommunityWorkspace::set_language;
    let m06: fn(
        &mut CommunityWorkspace,
        TdesktopThemePalette,
        String,
        &mut Context<CommunityWorkspace>,
    ) = CommunityWorkspace::sync_theme_and_locale;
    let m07: fn(&mut CommunityWorkspace, f32) = CommunityWorkspace::set_host_sidebar_width;
    let m08: fn(
        &mut CommunityWorkspace,
        CommunityIdentitiesResponse,
        &mut Context<CommunityWorkspace>,
    ) = CommunityWorkspace::apply_identities_response;
    let m09: fn(&mut CommunityWorkspace, Vec<String>) =
        CommunityWorkspace::set_known_owned_actor_ids;
    let m10: fn(
        &mut CommunityWorkspace,
        TelegramHumanSyncInput,
        Vec<TelegramBotSyncInput>,
        &mut Context<CommunityWorkspace>,
    ) = CommunityWorkspace::sync_identities;
    let m11: fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::bootstrap_initial_load;
    let m12: fn(&CommunityWorkspace, &str) -> bool = CommunityWorkspace::is_viewer_owned_actor;
    let m13: fn(
        &mut CommunityWorkspace,
        &str,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        &str,
        i64,
        &mut Context<CommunityWorkspace>,
    ) = CommunityWorkspace::on_realtime_event;
    let m14: fn(&CommunityWorkspace) -> bool = CommunityWorkspace::has_focused_text_input;
    let m15: fn(&CommunityWorkspace) -> String = CommunityWorkspace::active_input_text;
    let m16: fn(&CommunityWorkspace) -> Option<String> =
        CommunityWorkspace::active_input_ime_preedit;
    let m17: fn(&mut CommunityWorkspace, Option<&str>, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::set_ime_preedit;
    let m18: fn(&CommunityWorkspace) -> u64 = CommunityWorkspace::active_input_generation;
    let m19: fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::clear_active_input;
    let m20: fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::blur_active_input;
    let m21: fn(&mut CommunityWorkspace, &str, &mut Context<CommunityWorkspace>) -> bool =
        CommunityWorkspace::insert_text_to_active_input;
    let m22: fn(
        &mut CommunityWorkspace,
        &str,
        bool,
        bool,
        &mut Context<CommunityWorkspace>,
    ) -> bool = CommunityWorkspace::handle_non_char_key_input;
    let m23: fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) -> bool =
        CommunityWorkspace::handle_escape_key;
    let m24: fn(&mut CommunityWorkspace, CommunityRoute, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::navigate_to;
    let m25: fn(&mut CommunityWorkspace, CommunityRoute, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::replace_route;
    let m26: fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) =
        CommunityWorkspace::go_back;
    let m27: fn(&mut CommunityWorkspace, f32, &mut Context<CommunityWorkspace>) -> AnyElement =
        CommunityWorkspace::render_for_viewport_width;

    let bridge_table: [(&'static str, usize); 27] = [
        ("new", m01 as usize),
        ("emit_action", m02 as usize),
        ("take_pending_actions", m03 as usize),
        ("set_palette", m04 as usize),
        ("set_language", m05 as usize),
        ("sync_theme_and_locale", m06 as usize),
        ("set_host_sidebar_width", m07 as usize),
        ("apply_identities_response", m08 as usize),
        ("set_known_owned_actor_ids", m09 as usize),
        ("sync_identities", m10 as usize),
        ("bootstrap_initial_load", m11 as usize),
        ("is_viewer_owned_actor", m12 as usize),
        ("on_realtime_event", m13 as usize),
        ("has_focused_text_input", m14 as usize),
        ("active_input_text", m15 as usize),
        ("active_input_ime_preedit", m16 as usize),
        ("set_ime_preedit", m17 as usize),
        ("active_input_generation", m18 as usize),
        ("clear_active_input", m19 as usize),
        ("blur_active_input", m20 as usize),
        ("insert_text_to_active_input", m21 as usize),
        ("handle_non_char_key_input", m22 as usize),
        ("handle_escape_key", m23 as usize),
        ("navigate_to", m24 as usize),
        ("replace_route", m25 as usize),
        ("go_back", m26 as usize),
        ("render_for_viewport_width", m27 as usize),
    ];
    bridge_table
        .iter()
        .filter(|(name, addr)| !name.is_empty() && *addr != 0)
        .count()
}
