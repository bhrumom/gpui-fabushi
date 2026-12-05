//! Feature BSKY-F27 / F20-Notifications — Bluesky Grouped Notifications (`Like`/`Repost`/`Follow`
//! subject aggregation with stacked avatars, 6 Bluesky filter tabs, floating `RefreshPill`,
//! `Mark All Seen` resetting unread badge to `0`, plus all 13 Community notification kinds).

use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::extract_entities;
use gpui_telegram_proto::community_contracts::{
    ActorKind, CommunityNotificationDto, CommunityNotificationKind, MarkNotificationsReadRequest,
    VerifiedTier,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

use super::shared_widgets::{
    format_bsky_badge_count, format_relative_time, render_bsky_profile_badges,
    render_bsky_user_avatar, render_empty_state, render_loading_skeleton, BlueskyPalette,
    BskyAvatarKind,
};
use super::state::{
    CommunityRoute, CommunityWorkspaceAction, CommunityWorkspaceState, NotificationCategoryTab,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Canonical 6 Bluesky Notification filter tabs (`BSKY-F27`).
pub const BSKY_NOTIF_TABS: [&str; 6] = [
    "All",
    "People I follow",
    "Replies",
    "Follows",
    "Post alerts",
    "Bot Events",
];

/// Notification kinds aggregated by subject in Bluesky's grouped Notifications stream (`BSKY-F27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BskyNotificationGroupKind {
    Like,
    Repost,
    Follow,
}

/// Grouped or individual notification entry rendered in Bluesky `NotificationsScreen` (`BSKY-F27`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BskyGroupedNotificationRow {
    Grouped {
        kind: BskyNotificationGroupKind,
        subject_key: String,
        actor_names: Vec<String>,
        actor_handles: Vec<String>,
        actor_kinds: Vec<ActorKind>,
        count: usize,
        is_read: bool,
        latest_at_ms: i64,
        preview: String,
        post_id: Option<String>,
        first_notif: CommunityNotificationDto,
    },
    Individual(CommunityNotificationDto),
}

/// Aggregates `Like`/`UpvoteMilestone`, `Repost`, and `Follow` notifications by `(kind, subject)`
/// while keeping `Reply`, `Quote`, `Mention`, `BotSummon`, `BotReply`, `Award`, `ModAction`,
/// `PollEnded`, and `System` strictly as individual rows.
pub fn group_bsky_notifications(
    notifs: &[CommunityNotificationDto],
) -> Vec<BskyGroupedNotificationRow> {
    let mut rows: Vec<BskyGroupedNotificationRow> = Vec::with_capacity(notifs.len());
    let mut group_indices: HashMap<(BskyNotificationGroupKind, String), usize> = HashMap::new();

    for n in notifs {
        let group_key = match n.kind {
            CommunityNotificationKind::Like | CommunityNotificationKind::UpvoteMilestone => {
                let subj = n
                    .target_post_id
                    .as_deref()
                    .or(n.target_comment_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("post")
                    .to_string();
                Some((BskyNotificationGroupKind::Like, subj))
            }
            CommunityNotificationKind::Repost => {
                let subj = n
                    .target_post_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("post")
                    .to_string();
                Some((BskyNotificationGroupKind::Repost, subj))
            }
            CommunityNotificationKind::Follow => {
                let subj = if n.recipient_actor_id.trim().is_empty() {
                    "follow".to_string()
                } else {
                    n.recipient_actor_id.trim().to_string()
                };
                Some((BskyNotificationGroupKind::Follow, subj))
            }
            CommunityNotificationKind::Reply
            | CommunityNotificationKind::Mention
            | CommunityNotificationKind::Quote
            | CommunityNotificationKind::Award
            | CommunityNotificationKind::ModAction
            | CommunityNotificationKind::BotSummon
            | CommunityNotificationKind::BotReply
            | CommunityNotificationKind::PollEnded
            | CommunityNotificationKind::System => None,
        };

        if let Some((gkind, subj)) = group_key {
            if let Some(&idx) = group_indices.get(&(gkind, subj.clone())) {
                if let Some(BskyGroupedNotificationRow::Grouped {
                    actor_names,
                    actor_handles,
                    actor_kinds,
                    count,
                    is_read,
                    latest_at_ms,
                    preview,
                    ..
                }) = rows.get_mut(idx)
                {
                    *count += 1;
                    *is_read = *is_read && n.is_read;
                    if n.created_at_ms > *latest_at_ms {
                        *latest_at_ms = n.created_at_ms;
                    }
                    if preview.is_empty() && !n.preview_text.trim().is_empty() {
                        *preview = n.preview_text.clone();
                    }
                    let dup = !n.actor_handle.is_empty()
                        && actor_handles
                            .iter()
                            .any(|h| h.eq_ignore_ascii_case(&n.actor_handle));
                    if !dup {
                        actor_names.push(n.actor_display_name.clone());
                        actor_handles.push(n.actor_handle.clone());
                        actor_kinds.push(n.actor_kind);
                    }
                }
            } else {
                let idx = rows.len();
                group_indices.insert((gkind, subj.clone()), idx);
                rows.push(BskyGroupedNotificationRow::Grouped {
                    kind: gkind,
                    subject_key: subj,
                    actor_names: vec![n.actor_display_name.clone()],
                    actor_handles: vec![n.actor_handle.clone()],
                    actor_kinds: vec![n.actor_kind],
                    count: 1,
                    is_read: n.is_read,
                    latest_at_ms: n.created_at_ms,
                    preview: n.preview_text.clone(),
                    post_id: n.target_post_id.clone(),
                    first_notif: n.clone(),
                });
            }
        } else {
            rows.push(BskyGroupedNotificationRow::Individual(n.clone()));
        }
    }

    rows
}

/// Triggers the Bluesky Notifications floating `RefreshPill`, hiding the pill and marking
/// a live reload request on `CommunityWorkspaceState` (`BSKY-F27`).
pub fn trigger_bsky_notifications_refresh_pill(state: &mut CommunityWorkspaceState) -> bool {
    state.bsky_notif_refresh_pill_visible = false;
    state.bsky_notif_reload_count = state.bsky_notif_reload_count.saturating_add(1);
    state.notifications_gen = state.notifications_gen.wrapping_add(1);
    state.notifications_loading = true;
    true
}

/// Marks all cached notifications as read, resets `unread_notifications = 0`, hides the
/// refresh pill, and returns `(0, CommunityWorkspaceAction::UnreadCountChanged(0))` (`BSKY-F27`).
pub fn apply_bsky_mark_all_seen(
    state: &mut CommunityWorkspaceState,
) -> (u32, CommunityWorkspaceAction) {
    for n in &mut state.notifications {
        n.is_read = true;
    }
    state.unread_notifications = 0;
    state.bsky_notif_refresh_pill_visible = false;
    (0, CommunityWorkspaceAction::UnreadCountChanged(0))
}

fn localized_bsky_notif_tab(label: &'static str, lang: &str) -> &'static str {
    if !lang.starts_with("zh") {
        return label;
    }
    match label {
        "All" => "全部",
        "People I follow" => "我关注的人",
        "Replies" => "回复",
        "Follows" => "关注",
        "Post alerts" => "帖子提醒",
        "Bot Events" => "Bot 动态",
        other => other,
    }
}

fn category_label(tab: NotificationCategoryTab, lang: &str) -> &'static str {
    match tab {
        NotificationCategoryTab::All => tr_str(lang, "全部", "All"),
        NotificationCategoryTab::Mentions => tr_str(lang, "@提及", "Mentions"),
        NotificationCategoryTab::Replies => tr_str(lang, "回复", "Replies"),
        NotificationCategoryTab::VotesLikes => tr_str(lang, "赞同与喜欢", "Votes & Likes"),
        NotificationCategoryTab::RepostsQuotes => tr_str(lang, "转发与引用", "Reposts & Quotes"),
        NotificationCategoryTab::Follows => tr_str(lang, "关注", "Follows"),
        NotificationCategoryTab::BotActivity => tr_str(lang, "Bot 动态", "Bot Activity"),
        NotificationCategoryTab::Moderation => tr_str(lang, "审核与系统", "Moderation"),
    }
}

fn notif_kind_meta(
    kind: CommunityNotificationKind,
    bsky: &BlueskyPalette,
    lang: &str,
) -> (IconName, u32, &'static str) {
    match kind {
        CommunityNotificationKind::Mention => (
            IconName::BotRobot,
            bsky.primary_500,
            tr_str(lang, "提及了你", "mentioned you"),
        ),
        CommunityNotificationKind::Reply => (
            IconName::Reply,
            bsky.primary_500,
            tr_str(lang, "回复了你", "replied to you"),
        ),
        CommunityNotificationKind::Like => (
            IconName::HeartReaction,
            bsky.like_pink,
            tr_str(lang, "喜欢了你的帖子", "liked your post"),
        ),
        CommunityNotificationKind::UpvoteMilestone => (
            IconName::UpvoteArrow,
            bsky.like_pink,
            tr_str(lang, "达到赞同里程碑", "hit an upvote milestone"),
        ),
        CommunityNotificationKind::Quote => (
            IconName::Repost,
            bsky.positive_500,
            tr_str(lang, "引用了你的帖子", "quoted your post"),
        ),
        CommunityNotificationKind::Repost => (
            IconName::Repost,
            bsky.positive_500,
            tr_str(lang, "转发了你的帖子", "reposted your post"),
        ),
        CommunityNotificationKind::Follow => (
            IconName::ContactsUsers,
            bsky.primary_500,
            tr_str(lang, "关注了你", "followed you"),
        ),
        CommunityNotificationKind::Award => (
            IconName::CommunityAward,
            0xF59E0B,
            tr_str(lang, "打赏了你的内容", "awarded your content"),
        ),
        CommunityNotificationKind::ModAction => (
            IconName::ShieldMod,
            bsky.labeler_purple,
            tr_str(lang, "执行了审核操作", "took a moderation action"),
        ),
        CommunityNotificationKind::BotSummon => (
            IconName::BotRobot,
            bsky.labeler_purple,
            tr_str(lang, "召唤了 AI Bot", "summoned an AI Bot"),
        ),
        CommunityNotificationKind::BotReply => (
            IconName::BotRobot,
            bsky.labeler_purple,
            tr_str(lang, "作为 AI Bot 回复了你", "replied as an AI Bot"),
        ),
        CommunityNotificationKind::PollEnded => (
            IconName::Poll,
            bsky.primary_500,
            tr_str(lang, "投票已结束", "poll has ended"),
        ),
        CommunityNotificationKind::System => (
            IconName::ChannelMegaphone,
            bsky.text_contrast_medium,
            tr_str(lang, "系统通知", "system update"),
        ),
    }
}

impl CommunityWorkspace {
    pub fn set_notification_category(
        &mut self,
        category: NotificationCategoryTab,
        cx: &mut Context<Self>,
    ) {
        self.state.bsky_notif_filter = "All".to_string();
        if self.state.notif_category != category {
            self.state.notif_category = category;
            cx.notify();
        }
    }

    pub fn set_bsky_notification_filter(&mut self, filter_label: String, cx: &mut Context<Self>) {
        self.state.bsky_notif_filter = filter_label.clone();
        self.state.notif_category = match filter_label.as_str() {
            "Replies" => NotificationCategoryTab::Replies,
            "Follows" => NotificationCategoryTab::Follows,
            "Bot Events" => NotificationCategoryTab::BotActivity,
            _ => NotificationCategoryTab::All,
        };
        cx.notify();
    }

    pub fn trigger_notifications_refresh_pill(&mut self, cx: &mut Context<Self>) {
        let _ = trigger_bsky_notifications_refresh_pill(&mut self.state);
        self.load_notifications(cx);
    }

    /// Marks all notifications seen (optimistically emitting `UnreadCountChanged(0)`, calling
    /// legacy `mark_all_notifications_read`, and updating ATProto `updateSeen` when authenticated).
    pub fn mark_all_notifications_seen_bsky(&mut self, cx: &mut Context<Self>) {
        let (_, action) = apply_bsky_mark_all_seen(&mut self.state);
        self.emit_action(action, cx);
        self.mark_all_notifications_read(cx);
        if self.facade.atproto_session().is_some() {
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_community_tokio(&handle, async move {
                    let _ = facade.bsky_update_seen(None).await;
                })
                .await;
            })
            .detach();
        }
    }

    pub fn toggle_notifications_unread_only(&mut self, cx: &mut Context<Self>) {
        self.state.notif_unread_only = !self.state.notif_unread_only;
        cx.notify();
    }

    /// Marks a single notification read via `facade.mark_notifications_read`, updating local state
    /// immediately and keeping sidebar/rail unread badges synchronized.
    pub fn mark_single_notification_read(&mut self, notif_id: String, cx: &mut Context<Self>) {
        let mut was_unread = false;
        for n in &mut self.state.notifications {
            if n.notif_id == notif_id && !n.is_read {
                n.is_read = true;
                was_unread = true;
            }
        }
        if was_unread {
            self.state.unread_notifications = self.state.unread_notifications.saturating_sub(1);
            let next_unread = self.state.unread_notifications;
            self.emit_action(CommunityWorkspaceAction::UnreadCountChanged(next_unread), cx);
        }
        self.state.notifications_gen = self.state.notifications_gen.wrapping_add(1);
        let my_gen = self.state.notifications_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let expected_actor_id = self.state.active_actor_id.clone();
        self.state.notifications_loading = false;
        let nid_cb = notif_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade
                    .mark_notifications_read(&MarkNotificationsReadRequest {
                        notif_ids: Some(vec![notif_id]),
                    })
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
                        let mut patched_stale = false;
                        for n in &mut this.state.notifications {
                            if n.notif_id == nid_cb && !n.is_read {
                                n.is_read = true;
                                patched_stale = true;
                            }
                        }
                        let unread = resp.unread_count.min(u32::MAX as u64) as u32;
                        if this.state.notifications_gen == my_gen {
                            this.state.notifications_loading = false;
                            this.state.unread_notifications = unread;
                            this.emit_action(
                                CommunityWorkspaceAction::UnreadCountChanged(unread),
                                cx,
                            );
                        } else if this.state.notifications_loading {
                            this.load_notifications(cx);
                        } else if patched_stale || unread < this.state.unread_notifications {
                            let clamped = this.state.unread_notifications.min(unread);
                            this.state.unread_notifications = clamped;
                            this.emit_action(
                                CommunityWorkspaceAction::UnreadCountChanged(clamped),
                                cx,
                            );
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

    /// Marks an unread notification read and jumps directly to its target post/comment,
    /// community `c/<slug>`, or `@handle` actor profile.
    pub fn open_notification_target(
        &mut self,
        notif: CommunityNotificationDto,
        cx: &mut Context<Self>,
    ) {
        if !notif.is_read {
            self.mark_single_notification_read(notif.notif_id.clone(), cx);
        }
        if let Some(pid) = notif
            .target_post_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.state.detail_opened_from_notification = true;
            self.state.detail_focused_comment_id = notif
                .target_comment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            self.open_post_detail(pid.to_string(), cx);
            return;
        }
        let entities = extract_entities(&notif.preview_text);
        if let Some(slug) = entities.communities.first() {
            self.navigate_to(CommunityRoute::CommunityPage(slug.clone()), cx);
            return;
        }
        let handle = notif.actor_handle.trim();
        if !handle.is_empty() {
            self.open_actor_profile(handle.to_string(), cx);
            return;
        }
        let actor_id = notif.actor_id.trim();
        if !actor_id.is_empty() {
            self.open_actor_profile(actor_id.to_string(), cx);
        }
    }
}

pub fn render_notifications_view(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-notifications")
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
                .child(tr_str(&ws.language_id, "社区通知", "Notifications")),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(rgb(pal.text_secondary))
                .child(format!("{} items", ws.state.feed_items.len())),
        )
        .into_any_element()
}
