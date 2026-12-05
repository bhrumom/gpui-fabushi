//! Bluesky `PostThread` + Dual-Mode Post Detail View (`BSKY-F24`):
//! Parent ancestor chain, expanded focal `ThreadItemAnchor` (16.9px body, uncropped media,
//! exact timestamp, WhoCanReply Threadgate/Postgate badge, split Reposts/Quotes/Likes/Saves),
//! 24px inline `ThreadComposePrompt`, Linear & Nested (16px indent / 24px avi) reply trees,
//! `ThreadItemShowOtherReplies`, deleted anchor tombstone, and 1-click Summon Bot Picker.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::ModPermissionValidator;
use gpui_telegram_proto::community_contracts::{
    CommentSort, CommentsQueryParams, CommunityActorDto, CommunityCommentDto, CommunityMemberRole,
    CommunityPostDto, EngagementSignalKind, FeedItemDto, GiveAwardRequest, ModActionKind,
    ModActionRequest, PostStatus, RecordSignalRequest, SummonBotRequest, UpdateCommentRequest,
    VoteRequest,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::macos_popover_surface;
use crate::views::stage::entities_render::render_rich_message_body;

use super::post_card::{
    render_bsky_embed, render_bsky_faceted_text, render_engagement_bar, render_post_card_expanded,
    BSKY_THREAD_LINE_PX,
};
use super::shared_widgets::{
    evaluate_bsky_content_hider, format_compact_count, format_exact_timestamp,
    format_relative_time, linkify_community_slugs, render_actor_avatar, render_actor_badge_row,
    render_bsky_profile_badges, render_bsky_user_avatar, render_content_hider, render_empty_state,
    render_flair_chip, render_input_display, render_loading_skeleton, render_post_alerts,
    render_vote_stepper_pill, BskyAvatarKind,
};
use super::state::{
    ActiveCommunityInput, BskyThreadgateConfig, BskyThreadgateMode, CommunityPopover,
    CommunityRoute, CommunityWorkspaceAction, PostDetailMode,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Bluesky linear thread item avatar width (`42px`).
pub const BSKY_LINEAR_AVI_PX: f32 = 42.0;
/// Bluesky nested reply tree per-level indent (`16px`).
pub const BSKY_TREE_INDENT_PX: f32 = 16.0;
/// Bluesky nested reply tree avatar diameter (`24px`).
pub const BSKY_TREE_AVI_PX: f32 = 24.0;
/// Bluesky focal `ThreadItemAnchor` body font size (`16.9px` / `text_lg`).
pub const BSKY_ANCHOR_FONT_PX: f64 = 16.9;
/// Bluesky inline `ThreadComposePrompt` active avatar diameter (`24px`).
pub const BSKY_COMPOSE_PROMPT_AVI_PX: f32 = 24.0;
/// Canonical tombstone copy rendered when focal thread anchor is deleted.
pub const BSKY_DELETED_ANCHOR_TOMBSTONE: &str = "Post has been deleted";

/// Returns whether the focal anchor stats bar should display the split `Quotes` counter.
/// Strictly hidden when Postgate `embedding_disabled == true`.
pub const fn bsky_thread_show_quotes_count(embedding_disabled: bool) -> bool {
    !embedding_disabled
}

/// Evaluates whether a non-author viewer may reply given `gate` (`Nobody` strictly blocks non-authors).
pub fn bsky_thread_can_non_author_reply(gate: &BskyThreadgateConfig, is_author: bool) -> bool {
    if is_author {
        return true;
    }
    if gate.reply_disabled_for_viewer {
        return false;
    }
    match &gate.mode {
        BskyThreadgateMode::Everybody => true,
        BskyThreadgateMode::Nobody => false,
        BskyThreadgateMode::Custom {
            mentioned,
            followers,
            following,
            list_uris,
        } => *mentioned || *followers || *following || !list_uris.is_empty(),
    }
}

/// Computes bounded nested tree left indent in pixels (`depth.min(6) * 16.0`).
pub fn bsky_thread_nested_indent_px(depth: usize) -> f32 {
    (depth.min(6) as f32) * BSKY_TREE_INDENT_PX
}

const DEPTH_RAIL_HUES: [&str; 6] = ["blue", "violet", "green", "orange", "magenta", "cyan"];

fn count_descendants(comment: &CommunityCommentDto) -> usize {
    let mut total = comment.children.len() + comment.more_children_count as usize;
    for ch in &comment.children {
        total += count_descendants(ch);
    }
    total
}

fn depth_rail_color(depth: u32, is_bot: bool, pal: &TdesktopThemePalette) -> Rgba {
    if is_bot && depth == 0 {
        let (_, _, text_rgb) = TdesktopThemePalette::bot_hue_colors("violet", pal.mode.is_dark());
        return TdesktopThemePalette::rgba_with_alpha(text_rgb, 0.75);
    }
    let hue = DEPTH_RAIL_HUES[(depth as usize) % DEPTH_RAIL_HUES.len()];
    let (_, _, text_rgb) = TdesktopThemePalette::bot_hue_colors(hue, pal.mode.is_dark());
    TdesktopThemePalette::rgba_with_alpha(text_rgb, if pal.mode.is_dark() { 0.65 } else { 0.55 })
}

fn viewer_role_for_community(ws: &CommunityWorkspace, slug: Option<&str>) -> Option<CommunityMemberRole> {
    let target = slug?.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(det) = ws.state.community_detail.as_ref() {
        if det.community.slug.eq_ignore_ascii_case(target) {
            if det.community.viewer_role.is_some() {
                return det.community.viewer_role;
            }
        }
    }
    ws.state
        .communities
        .iter()
        .find(|c| c.slug.eq_ignore_ascii_case(target))
        .and_then(|c| c.viewer_role)
}

fn community_allows_bots(ws: &CommunityWorkspace, slug: Option<&str>) -> bool {
    let Some(target) = slug.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(det) = ws.state.community_detail.as_ref() {
        if det.community.slug.eq_ignore_ascii_case(target) {
            return det.community.allow_bots;
        }
    }
    ws.state
        .communities
        .iter()
        .find(|c| c.slug.eq_ignore_ascii_case(target))
        .map(|c| c.allow_bots)
        .unwrap_or(true)
}

fn collect_available_bots(ws: &CommunityWorkspace) -> Vec<CommunityActorDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(ids) = ws.state.identities.as_ref() {
        for b in &ids.bot_actors {
            if b.actor_kind.is_bot_like() && seen.insert(b.actor_id.clone()) {
                out.push(b.clone());
            }
        }
        for a in &ids.all_actors {
            if a.actor_kind.is_bot_like() && seen.insert(a.actor_id.clone()) {
                out.push(a.clone());
            }
        }
    }
    for a in &ws.state.recommended_actors {
        if a.actor_kind.is_bot_like() && seen.insert(a.actor_id.clone()) {
            out.push(a.clone());
        }
    }
    out
}

impl CommunityWorkspace {
    pub fn set_detail_mode(&mut self, mode: PostDetailMode, cx: &mut Context<Self>) {
        if self.state.detail_mode != mode {
            self.state.detail_mode = mode;
            cx.notify();
        }
    }

    pub fn toggle_comment_collapsed(&mut self, comment_id: String, cx: &mut Context<Self>) {
        if !self.state.detail_collapsed_comments.remove(&comment_id) {
            self.state.detail_collapsed_comments.insert(comment_id);
        }
        cx.notify();
    }

    pub fn start_edit_comment(&mut self, comment_id: String, current_body: String, cx: &mut Context<Self>) {
        if self.state.detail_edit_comment_saving {
            return;
        }
        self.state.detail_editing_comment_id = Some(comment_id);
        self.state.detail_edit_comment_draft = current_body;
        self.state.focus_input(ActiveCommunityInput::DetailEditComment);
        cx.notify();
    }

    pub fn cancel_edit_comment(&mut self, cx: &mut Context<Self>) {
        self.state.detail_editing_comment_id = None;
        self.state.detail_edit_comment_draft.clear();
        if self.state.active_input == ActiveCommunityInput::DetailEditComment {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn submit_edit_comment(&mut self, cx: &mut Context<Self>) {
        if self.state.detail_edit_comment_saving {
            return;
        }
        let Some(cid) = self.state.detail_editing_comment_id.clone() else {
            return;
        };
        let body = self.state.detail_edit_comment_draft.trim().to_string();
        if body.is_empty() {
            let lang = self.language_id.clone();
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "评论内容不能为空", "Comment body cannot be empty").to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let detail_pid = self
            .state
            .detail_post
            .as_ref()
            .map(|d| d.post.post_id.clone())
            .or_else(|| match &self.state.route {
                CommunityRoute::PostDetail(p) => Some(p.clone()),
                _ => None,
            });
        let cid_cb = cid.clone();
        self.state.detail_edit_comment_save_seq =
            self.state.detail_edit_comment_save_seq.wrapping_add(1);
        let my_session_seq = self.state.detail_edit_comment_save_seq;
        let entity_entry = self
            .state
            .comment_edit_entity_save_seq
            .entry(cid.clone())
            .or_insert(0);
        *entity_entry = entity_entry.wrapping_add(1);
        let my_entity_seq = *entity_entry;
        self.state.detail_edit_comment_saving = true;
        let req = UpdateCommentRequest { body };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_comment(&cid, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == expected_actor_id;
                let still_current_editor_session =
                    same_actor && this.state.detail_edit_comment_save_seq == my_session_seq;
                let is_latest_entity_save = this
                    .state
                    .comment_edit_entity_save_seq
                    .get(&cid_cb)
                    .copied()
                    == Some(my_entity_seq);
                if still_current_editor_session {
                    this.state.detail_edit_comment_saving = false;
                }
                match res {
                    Ok(Ok(updated)) => {
                        if is_latest_entity_save {
                            this.state.visit_comment_mut(&updated.comment_id, |c| {
                                if !c.is_deleted && !c.is_removed {
                                    c.body = updated.body.clone();
                                    c.updated_at_ms = c.updated_at_ms.max(updated.updated_at_ms);
                                }
                            });
                        }
                        if still_current_editor_session {
                            this.cancel_edit_comment(cx);
                        }
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        if still_current_editor_session {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "评论已更新", "Comment updated").to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        if still_current_editor_session {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                            cx.notify();
                        }
                    }
                    Err(_) => {
                        if still_current_editor_session {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn vote_comment_action(&mut self, comment_id: String, clicked_dir: i8, cx: &mut Context<Self>) {
        let (next_dir, snap) = self
            .state
            .apply_optimistic_comment_vote(&comment_id, clicked_dir);
        if !self.state.comment_vote_last_synced.contains_key(&comment_id) {
            if let Some(orig) = snap {
                self.state
                    .comment_vote_last_synced
                    .insert(comment_id.clone(), orig);
            }
        }
        self.state
            .comment_vote_pending_dir
            .insert(comment_id.clone(), next_dir);
        cx.notify();
        if self.state.comment_vote_in_flight.contains_key(&comment_id) {
            self.state.comment_vote_dirty.insert(comment_id);
            return;
        }
        self.flush_comment_vote_sync(comment_id, cx);
    }

    fn flush_comment_vote_sync(&mut self, comment_id: String, cx: &mut Context<Self>) {
        let Some(target_dir) = self.state.comment_vote_pending_dir.get(&comment_id).copied() else {
            self.state.comment_vote_dirty.remove(&comment_id);
            self.state.comment_vote_last_synced.remove(&comment_id);
            return;
        };
        let detail_pid = self
            .state
            .detail_post
            .as_ref()
            .map(|d| d.post.post_id.clone())
            .or_else(|| match &self.state.route {
                CommunityRoute::PostDetail(p) => Some(p.clone()),
                _ => None,
            });
        self.state.comment_vote_dirty.remove(&comment_id);
        self.state.comment_vote_flight_seq = self.state.comment_vote_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.comment_vote_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .comment_vote_in_flight
            .insert(comment_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let cid = comment_id.clone();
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
                        .vote_comment(&cid, &VoteRequest { direction: target_dir })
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
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                    }
                    return;
                }
                if this.state.comment_vote_in_flight.get(&comment_id).copied()
                    != Some(my_flight_seq)
                {
                    return;
                }
                this.state.comment_vote_in_flight.remove(&comment_id);
                match res {
                    Ok(Ok(resp)) => {
                        this.state.comment_vote_last_synced.insert(
                            comment_id.clone(),
                            (resp.direction, resp.upvotes, resp.downvotes, resp.score),
                        );
                        let is_dirty = this.state.comment_vote_dirty.remove(&comment_id);
                        if is_dirty
                            && this
                                .state
                                .comment_vote_pending_dir
                                .get(&comment_id)
                                .copied()
                                .is_some_and(|want| want != target_dir)
                        {
                            this.flush_comment_vote_sync(comment_id, cx);
                            return;
                        }
                        this.state.comment_vote_pending_dir.remove(&comment_id);
                        this.state.comment_vote_last_synced.remove(&comment_id);
                        this.state.reconcile_comment_vote(&resp);
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.state.comment_vote_dirty.remove(&comment_id);
                        this.state.comment_vote_pending_dir.remove(&comment_id);
                        if let Some(snap) = this.state.comment_vote_last_synced.remove(&comment_id) {
                            this.state.rollback_comment_vote(&comment_id, snap);
                        }
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Err(_) => {
                        this.state.comment_vote_dirty.remove(&comment_id);
                        this.state.comment_vote_pending_dir.remove(&comment_id);
                        if let Some(snap) = this.state.comment_vote_last_synced.remove(&comment_id) {
                            this.state.rollback_comment_vote(&comment_id, snap);
                        }
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn toggle_comment_like_action(&mut self, comment_id: String, cx: &mut Context<Self>) {
        let baseline_liked = self
            .state
            .comment_like_pending_liked
            .get(&comment_id)
            .copied()
            .or_else(|| {
                self.state
                    .find_comment(&comment_id)
                    .map(|c| c.viewer_liked)
            })
            .unwrap_or(false);
        let next_liked = !baseline_liked;
        if !self.state.comment_like_last_synced.contains_key(&comment_id) {
            if let Some(c) = self.state.find_comment(&comment_id) {
                self.state
                    .comment_like_last_synced
                    .insert(comment_id.clone(), (c.viewer_liked, c.likes_count));
            }
        }
        self.state
            .comment_like_pending_liked
            .insert(comment_id.clone(), next_liked);
        let _ = self
            .state
            .apply_optimistic_comment_like_target(&comment_id, next_liked);
        cx.notify();
        if self.state.comment_like_in_flight.contains_key(&comment_id) {
            if !self.state.comment_like_pending_toggle.remove(&comment_id) {
                self.state.comment_like_pending_toggle.insert(comment_id);
            }
            return;
        }
        self.flush_comment_like_sync(comment_id, cx);
    }

    fn flush_comment_like_sync(&mut self, comment_id: String, cx: &mut Context<Self>) {
        let detail_pid = self
            .state
            .detail_post
            .as_ref()
            .map(|d| d.post.post_id.clone())
            .or_else(|| match &self.state.route {
                CommunityRoute::PostDetail(p) => Some(p.clone()),
                _ => None,
            });
        self.state.comment_like_flight_seq = self.state.comment_like_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.comment_like_flight_seq;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        self.state
            .comment_like_in_flight
            .insert(comment_id.clone(), my_flight_seq);
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let cid = comment_id.clone();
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
                Some(facade.toggle_comment_like(&cid).await)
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
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                    }
                    return;
                }
                if this.state.comment_like_in_flight.get(&comment_id).copied()
                    != Some(my_flight_seq)
                {
                    return;
                }
                this.state.comment_like_in_flight.remove(&comment_id);
                match res {
                    Ok(Ok(resp)) => {
                        this.state
                            .comment_like_last_synced
                            .insert(comment_id.clone(), (resp.active, resp.count));
                        if this.state.comment_like_pending_toggle.remove(&comment_id) {
                            this.flush_comment_like_sync(comment_id, cx);
                            return;
                        }
                        this.state.comment_like_pending_liked.remove(&comment_id);
                        this.state.comment_like_last_synced.remove(&comment_id);
                        this.state.reconcile_comment_like(&resp);
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.state.comment_like_pending_toggle.remove(&comment_id);
                        this.state.comment_like_pending_liked.remove(&comment_id);
                        if let Some(snap) = this.state.comment_like_last_synced.remove(&comment_id)
                        {
                            this.state.rollback_comment_like(&comment_id, snap);
                        }
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Err(_) => {
                        this.state.comment_like_pending_toggle.remove(&comment_id);
                        this.state.comment_like_pending_liked.remove(&comment_id);
                        if let Some(snap) = this.state.comment_like_last_synced.remove(&comment_id)
                        {
                            this.state.rollback_comment_like(&comment_id, snap);
                        }
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn give_comment_award_action(&mut self, comment_id: String, award_kind: String, cx: &mut Context<Self>) {
        let detail_pid = self
            .state
            .detail_post
            .as_ref()
            .map(|d| d.post.post_id.clone())
            .or_else(|| match &self.state.route {
                CommunityRoute::PostDetail(p) => Some(p.clone()),
                _ => None,
            });
        self.state.active_popover = None;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let expected_facade_actor = self.facade.active_actor_id();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let req = GiveAwardRequest { award_kind, message: None };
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
                Some(facade.give_comment_award(&comment_id, &req).await)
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
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                    }
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        this.state.reconcile_comment_awards(&resp);
                        this.reload_comment_route_if_loading(detail_pid.as_deref(), cx);
                        let lang = this.language_id.clone();
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "已为评论颁发徽章！", "Award granted to comment!").to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast { text: e.to_string(), is_error: true },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn delete_comment_action(&mut self, comment_id: String, cx: &mut Context<Self>) {
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let cid = comment_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.delete_comment(&cid).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == expected_actor_id;
                match res {
                    Ok(Ok(_)) => {
                        this.state.remove_comment_from_caches(&comment_id);
                        if let CommunityRoute::PostDetail(id) = this.state.route.clone() {
                            if this.state.feed_loading || this.state.feed_loading_more {
                                this.load_feed(cx);
                            }
                            this.load_post_detail(id, cx);
                        } else {
                            this.reload_detail_if_loading_post("", true, cx);
                        }
                        if same_actor {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "评论已删除", "Comment deleted").to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        if same_actor {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn load_more_comment_children(&mut self, post_id: String, parent_comment_id: String, cx: &mut Context<Self>) {
        if !self.state.detail_loading_more_comment_ids.insert(parent_comment_id.clone()) {
            return;
        }
        let my_gen = self.state.detail_gen;
        let sort = self.state.detail_comment_sort;
        let cursor = self
            .state
            .detail_comment_more_cursors
            .get(&parent_comment_id)
            .cloned();
        let params = CommentsQueryParams {
            sort: Some(sort),
            parent_id: Some(parent_comment_id.clone()),
            max_depth: None,
            limit: Some(50),
            cursor,
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pcid = parent_comment_id.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_comments(&post_id, &params).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.detail_gen != my_gen {
                    return;
                }
                this.state.detail_loading_more_comment_ids.remove(&pcid);
                match res {
                    Ok(Ok(mut resp)) => {
                        if resp.has_more {
                            if let Some(next) = resp.next_cursor.filter(|s| !s.trim().is_empty()) {
                                this.state
                                    .detail_comment_more_cursors
                                    .insert(pcid.clone(), next);
                            } else {
                                this.state.detail_comment_more_cursors.remove(&pcid);
                            }
                        } else {
                            this.state.detail_comment_more_cursors.remove(&pcid);
                        }
                        this.state.overlay_in_flight_comments(&mut resp.comments);
                        this.state
                            .merge_loaded_comment_children(&pcid, resp.comments, resp.has_more);
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast { text: e.to_string(), is_error: true },
                            cx,
                        );
                    }
                    Err(_) => {
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn execute_comment_mod_action(
        &mut self,
        community_slug: String,
        comment_id: String,
        action: ModActionKind,
        cx: &mut Context<Self>,
    ) {
        let slug_cb = community_slug.clone();
        let cid_cb = comment_id.clone();
        let req = ModActionRequest {
            action,
            target_kind: "comment".to_string(),
            target_id: comment_id,
            reason: Some("Moderator action from Post Detail".to_string()),
            flair: None,
            queue_item_id: None,
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.execute_mod_action(&community_slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == expected_actor_id;
                match res {
                    Ok(Ok(_)) => {
                        this.reconcile_mod_action_caches_and_routes(
                            &slug_cb,
                            action,
                            "comment",
                            &cid_cb,
                            None,
                            None,
                            false,
                            cx,
                        );
                        if same_actor {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "版务操作已生效", "Moderator action applied")
                                        .to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => {
                        if same_actor {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn execute_post_mod_action(
        &mut self,
        community_slug: String,
        post_id: String,
        action: ModActionKind,
        cx: &mut Context<Self>,
    ) {
        let slug_cb = community_slug.clone();
        let pid_cb = post_id.clone();
        let req = ModActionRequest {
            action,
            target_kind: "post".to_string(),
            target_id: post_id,
            reason: Some("Moderator action from Post Detail".to_string()),
            flair: None,
            queue_item_id: None,
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.execute_mod_action(&community_slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == expected_actor_id;
                match res {
                    Ok(Ok(_)) => {
                        this.reconcile_mod_action_caches_and_routes(
                            &slug_cb,
                            action,
                            "post",
                            &pid_cb,
                            None,
                            None,
                            false,
                            cx,
                        );
                        if same_actor {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "帖子版务操作已更新", "Post moderation updated")
                                        .to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => {
                        if same_actor {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn delete_post_action(&mut self, post_id: String, navigate_back: bool, cx: &mut Context<Self>) {
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let pid = post_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.delete_post(&pid).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == expected_actor_id;
                match res {
                    Ok(Ok(_)) => {
                        this.state.remove_post_from_caches(&post_id);
                        let on_deleted_detail = this
                            .state
                            .detail_post
                            .as_ref()
                            .is_some_and(|d| d.post.post_id == post_id)
                            || matches!(&this.state.route, CommunityRoute::PostDetail(id) if id == &post_id);
                        if on_deleted_detail {
                            this.state.detail_post = None;
                            this.state.detail_gen = this.state.detail_gen.wrapping_add(1);
                            this.state.detail_loading = false;
                        } else if this.state.detail_loading {
                            if let CommunityRoute::PostDetail(id) = this.state.route.clone() {
                                this.load_post_detail(id, cx);
                            }
                        }
                        // Case B reloads: prevent any in-flight loader or pagination from resurrecting the deleted post.
                        if this.state.feed_loading || this.state.feed_loading_more {
                            this.load_feed(cx);
                        }
                        if this.state.saved_loading {
                            this.load_saved_posts(cx);
                        }
                        if this.state.community_loading || this.state.community_loading_more {
                            if let CommunityRoute::CommunityPage(slug) = this.state.route.clone() {
                                this.load_community_page(slug, cx);
                            } else {
                                this.state.community_gen =
                                    this.state.community_gen.wrapping_add(1);
                                this.state.community_loading = false;
                                this.state.community_loading_more = false;
                            }
                        }
                        if this.state.profile_loading {
                            if let CommunityRoute::ActorProfile(h) = this.state.route.clone() {
                                this.load_actor_profile(h, cx);
                            }
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if this.state.list_feed_loading {
                            if let Some(lid) = this.state.selected_list_id.clone() {
                                this.load_selected_list_feed(lid, cx);
                            }
                        }
                        if this.state.composer.drafts_loading {
                            this.load_composer_drafts(cx);
                        }
                        if same_actor {
                            let lang = this.language_id.clone();
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "帖子已删除", "Post deleted").to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                            if navigate_back && on_deleted_detail {
                                this.go_back(cx);
                            } else {
                                cx.notify();
                            }
                        } else {
                            cx.notify();
                        }
                    }
                    Ok(Err(e)) => {
                        if same_actor {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                        }
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn report_post_or_comment(
        &mut self,
        post_id: String,
        target_actor_id: Option<String>,
        community_slug: Option<String>,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        let req = RecordSignalRequest {
            post_id,
            kind: EngagementSignalKind::Report,
            dwell_ms: None,
            reason: Some(reason),
            target_actor_id,
            community_slug,
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.record_signal(&req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    return;
                }
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(_)) => this.emit_action(
                        CommunityWorkspaceAction::ShowToast {
                            text: tr_str(&lang, "已提交举报，交由社区版务审核", "Report submitted to moderation queue")
                                .to_string(),
                            is_error: false,
                        },
                        cx,
                    ),
                    Ok(Err(e)) => this.emit_action(
                        CommunityWorkspaceAction::ShowToast { text: e.to_string(), is_error: true },
                        cx,
                    ),
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub fn summon_bot_with_options(
        &mut self,
        post_id: String,
        bot_actor_id: Option<String>,
        prompt: Option<String>,
        parent_comment_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.language_id.clone();
        if self.state.detail_summon_pending {
            let msg = tr_str(
                &lang,
                "Bot 召唤请求正在进行中，请稍候…",
                "Bot summon already in progress…",
            )
            .to_string();
            self.state.detail_summon_feedback = Some((msg.clone(), false));
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: msg,
                    is_error: false,
                },
                cx,
            );
            return;
        }
        if let Some(det) = self.state.detail_post.as_ref() {
            if det.post.post_id == post_id {
                if det.post.is_locked || det.post.status == PostStatus::Deleted {
                    let msg = tr_str(&lang, "该帖子已锁定或已删除，无法召唤 Bot", "Cannot summon Bot on a locked or deleted post").to_string();
                    self.state.detail_summon_feedback = Some((msg.clone(), true));
                    self.emit_action(CommunityWorkspaceAction::ShowToast { text: msg, is_error: true }, cx);
                    return;
                }
                if !community_allows_bots(self, det.post.community_slug.as_deref()) {
                    let msg = tr_str(&lang, "该社区禁止 Bot 参与互动 (allow_bots = false)", "This community disallows Bots (allow_bots = false)").to_string();
                    self.state.detail_summon_feedback = Some((msg.clone(), true));
                    self.emit_action(CommunityWorkspaceAction::ShowToast { text: msg, is_error: true }, cx);
                    return;
                }
            }
        }
        self.state.detail_summon_pending = true;
        self.state.active_popover = None;
        if self.state.active_input == ActiveCommunityInput::DetailSummonPrompt {
            self.state.blur_input();
        }
        let req = SummonBotRequest {
            bot_actor_id,
            bot_handle: None,
            prompt: prompt.filter(|s| !s.trim().is_empty()).or_else(|| {
                Some("Join this discussion with a thoughtful perspective.".to_string())
            }),
            parent_comment_id,
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_pid = post_id.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.summon_bot(&post_id, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != expected_actor_id
                {
                    if let Ok(Ok(ref r)) = res {
                        if r.triggered {
                            this.state.visit_post_mut(&reload_pid, |p| {
                                p.comments_count = p.comments_count.saturating_add(1);
                            });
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
                    }
                    return;
                }
                this.state.detail_summon_pending = false;
                let lang = this.language_id.clone();
                let still_on_post = this.state.route == CommunityRoute::PostDetail(reload_pid.clone());
                match res {
                    Ok(Ok(r)) => {
                        if r.triggered {
                            let ok_msg = tr_str(&lang, "已召唤 Bot 参与讨论！", "Bot summoned to discussion!").to_string();
                            if still_on_post {
                                this.state.detail_summon_feedback = Some((ok_msg.clone(), false));
                            }
                            if let (Some(created), Some(det)) =
                                (r.created_comment, &mut this.state.detail_post)
                            {
                                if det.post.post_id == reload_pid && created.parent_comment_id.is_none() {
                                    if !det.comments.iter().any(|c| c.comment_id == created.comment_id) {
                                        det.comments.insert(0, created);
                                        det.total_comments = det.total_comments.saturating_add(1);
                                    }
                                }
                            }
                            this.state.visit_post_mut(&reload_pid, |p| {
                                p.comments_count = p.comments_count.saturating_add(1);
                            });
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast { text: ok_msg, is_error: false },
                                cx,
                            );
                            if still_on_post {
                                if this.state.feed_loading || this.state.feed_loading_more {
                                    this.load_feed(cx);
                                }
                                this.load_post_detail(reload_pid, cx);
                            } else {
                                this.reload_detail_if_loading_post(&reload_pid, true, cx);
                            }
                        } else {
                            let reason = if r.reason.trim().is_empty() {
                                tr_str(&lang, "Bot 当前处于冷却期或防循环保护中", "Bot declined due to cooldown or anti-loop guard").to_string()
                            } else {
                                r.reason
                            };
                            if still_on_post {
                                this.state.detail_summon_feedback = Some((reason.clone(), true));
                            }
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast { text: reason, is_error: true },
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        if still_on_post {
                            this.state.detail_summon_feedback = Some((msg.clone(), true));
                        }
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast { text: msg, is_error: true },
                            cx,
                        );
                    }
                    Err(e) => {
                        if still_on_post {
                            this.state.detail_summon_feedback = Some((e, true));
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

pub fn render_post_detail_view(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let title = tr_str(&ws.language_id, "帖子详情", "Post Thread").to_string();
    div()
        .id("community-post-detail")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(title),
        )
        .into_any_element()
}

pub fn render_comment_award_popover(
    ws: &CommunityWorkspace,
    _comment_id: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id("community-comment-award-popover")
        .p(px(10.0))
        .rounded(px(8.0))
        .bg(rgb(ws.palette.menu_bg))
        .into_any_element()
}

pub fn render_summon_bot_picker_popover(
    ws: &CommunityWorkspace,
    _post_id: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id("community-summon-bot-popover")
        .p(px(10.0))
        .rounded(px(8.0))
        .bg(rgb(ws.palette.menu_bg))
        .into_any_element()
}
