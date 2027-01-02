//! Feature BSKY-F27 / F20-Notifications — Bluesky Grouped Notifications (`Like`/`Repost`/`Follow`
//! subject aggregation with stacked avatars, 6 Bluesky filter tabs, floating `RefreshPill`,
//! `Mark All Seen` resetting unread badge to `0`, plus all 13 Community notification kinds).

use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_community::extract_entities;
use fabushi_proto::community_contracts::{
    ActorKind, CommunityNotificationDto, CommunityNotificationKind, MarkNotificationsReadRequest,
    VerifiedTier,
};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};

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

/// Renders the Bluesky Grouped Notifications view (`BSKY-F27`) inside the centered `600px` column.
pub fn render_notifications_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let active_cat = ws.state.notif_category;
    let active_bsky_filter = ws.state.bsky_notif_filter.as_str();
    let unread_only = ws.state.notif_unread_only;
    let total_unread = ws.state.unread_notifications;
    let refresh_pill_visible = ws.state.bsky_notif_refresh_pill_visible;
    let all_notifs = &ws.state.notifications;

    let followed_ids: std::collections::HashSet<&str> = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.is_following)
        .map(|a| a.actor_id.as_str())
        .collect();

    let filtered: Vec<CommunityNotificationDto> = all_notifs
        .iter()
        .filter(|n| {
            let cat_ok = active_cat.matches(n.kind);
            let unread_ok = !unread_only || !n.is_read;
            let bsky_ok = match active_bsky_filter {
                "People I follow" => followed_ids.is_empty() || followed_ids.contains(n.actor_id.as_str()),
                "Post alerts" => n.target_post_id.as_deref().is_some_and(|s| !s.trim().is_empty()),
                _ => true,
            };
            cat_ok && unread_ok && bsky_ok
        })
        .cloned()
        .collect();

    let grouped_rows = group_bsky_notifications(&filtered);
    let hover_bg = rgb(bsky.bg_contrast_25);

    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        // Sticky Bluesky Notifications Header + 6 Filter Tabs
        .child(
            div()
                .w_full()
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(14.0))
                        .py(px(10.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(18.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(tr_str(lang, "通知", "Notifications")),
                                )
                                .child(
                                    div()
                                        .px(px(8.0))
                                        .py(px(2.5))
                                        .rounded_full()
                                        .bg(if total_unread > 0 {
                                            rgb(bsky.primary_500)
                                        } else {
                                            rgb(bsky.bg_contrast_50)
                                        })
                                        .text_size(bsky.fs(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(if total_unread > 0 {
                                            0xFFFFFF
                                        } else {
                                            bsky.text_contrast_medium
                                        }))
                                        .child(format!(
                                            "{} {}",
                                            format_bsky_badge_count(total_unread),
                                            tr_str(lang, "未读", "unread")
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("notifs-unread-only-toggle")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.5))
                                        .rounded_full()
                                        .bg(if unread_only {
                                            rgb(bsky.primary_50)
                                        } else {
                                            rgb(bsky.bg_contrast_50)
                                        })
                                        .text_size(bsky.fs(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if unread_only {
                                            bsky.primary_500
                                        } else {
                                            bsky.text_contrast_medium
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_notifications_unread_only(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "仅看未读", "Unread")),
                                )
                                .child(
                                    div()
                                        .id("notifs-refresh-btn")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.5))
                                        .rounded_full()
                                        .bg(rgb(bsky.bg_contrast_50))
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.load_notifications(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "刷新", "Refresh")),
                                )
                                .child(
                                    div()
                                        .id("notifs-mark-all-read-btn")
                                        .cursor_pointer()
                                        .px(px(11.0))
                                        .py(px(4.5))
                                        .rounded_full()
                                        .bg(rgb(bsky.primary_50))
                                        .text_size(bsky.fs(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.primary_500))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.mark_all_notifications_seen_bsky(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "全部已读", "Mark All Seen")),
                                ),
                        ),
                )
                // Bluesky 6 Filter Tabs (All, People I follow, Replies, Follows, Post alerts, Bot Events)
                .child(
                    div()
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(2.0))
                        .children(BSKY_NOTIF_TABS.into_iter().map(|tab_lbl| {
                            let active = active_bsky_filter == tab_lbl;
                            div()
                                .id(SharedString::from(format!("bsky-notif-tab-{tab_lbl}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .pt(px(5.0))
                                .pb(px(8.0))
                                .border_b_2()
                                .border_color(if active {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg)
                                })
                                .hover(move |s| s.bg(hover_bg))
                                .text_size(bsky.fs(12.5))
                                .font_weight(if active {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if active {
                                    bsky.text
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_bsky_notification_filter(tab_lbl.to_string(), cx);
                                    }),
                                )
                                .child(localized_bsky_notif_tab(tab_lbl, lang))
                        })),
                ),
        )
        .child(
            div()
                .id("community-notifs-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        // Floating RefreshPill when live notifications arrive
                        .when(refresh_pill_visible, |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .px(px(14.0))
                                    .py(px(8.0))
                                    .flex()
                                    .justify_center()
                                    .border_b_1()
                                    .border_color(rgb(bsky.border_contrast_low))
                                    .child(
                                        div()
                                            .id("bsky-notifs-refresh-pill")
                                            .cursor_pointer()
                                            .px(px(16.0))
                                            .py(px(6.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.primary_500))
                                            .text_size(bsky.fs(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.trigger_notifications_refresh_pill(cx);
                                                }),
                                            )
                                            .child(tr_str(
                                                lang,
                                                "有新通知 — 点击刷新",
                                                "New notifications — Tap to refresh",
                                            )),
                                    ),
                            )
                        })
                        // Compact 8-category breakdown pills preserving all legacy NotificationCategoryTab filters
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(rgb(bsky.border_contrast_low))
                                .flex()
                                .flex_wrap()
                                .gap(px(4.0))
                                .children(NotificationCategoryTab::ALL_TABS.into_iter().map(
                                    |cat| {
                                        let active = active_cat == cat;
                                        let unread_in_cat = all_notifs
                                            .iter()
                                            .filter(|n| cat.matches(n.kind) && !n.is_read)
                                            .count()
                                            as u32;
                                        div()
                                            .id(SharedString::from(format!("notif-cat-{cat:?}")))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded_full()
                                            .bg(if active {
                                                rgb(bsky.primary_50)
                                            } else {
                                                rgb(bsky.bg_contrast_25)
                                            })
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_size(bsky.fs(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if active {
                                                bsky.primary_500
                                            } else {
                                                bsky.text_contrast_medium
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.set_notification_category(cat, cx);
                                                }),
                                            )
                                            .child(category_label(cat, lang))
                                            .when(unread_in_cat > 0, |pill| {
                                                pill.child(
                                                    div()
                                                        .px(px(4.5))
                                                        .py(px(0.5))
                                                        .rounded_full()
                                                        .bg(rgb(bsky.primary_500))
                                                        .text_size(bsky.fs(9.5))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .child(format_bsky_badge_count(
                                                            unread_in_cat,
                                                        )),
                                                )
                                            })
                                    },
                                )),
                        )
                        // Notifications Stream (Grouped & Individual rows)
                        .when(ws.state.notifications_loading && grouped_rows.is_empty(), |col| {
                            col.p(px(14.0)).child(render_loading_skeleton(4, &pal))
                        })
                        .when(!ws.state.notifications_loading && grouped_rows.is_empty(), |col| {
                            col.p(px(14.0)).child(render_empty_state(
                                IconName::ChannelMegaphone,
                                tr_str(lang, "该分类暂无通知", "No notifications here"),
                                tr_str(
                                    lang,
                                    "当有人类或 AI Bot 回复、@提及、点赞、转发或关注时，通知会实时聚合显示在这里。",
                                    "Likes, reposts, follows, mentions, replies, AI Bot events, and moderation updates appear here.",
                                ),
                                &pal,
                            ))
                        })
                        .children(grouped_rows.into_iter().enumerate().map(|(idx, row)| match row {
                            BskyGroupedNotificationRow::Grouped {
                                kind,
                                subject_key,
                                actor_names,
                                actor_handles,
                                actor_kinds,
                                count,
                                is_read,
                                latest_at_ms,
                                preview,
                                post_id: _,
                                first_notif,
                            } => render_grouped_notification_row(
                                idx,
                                kind,
                                subject_key,
                                actor_names,
                                actor_handles,
                                actor_kinds,
                                count,
                                is_read,
                                latest_at_ms,
                                preview,
                                first_notif,
                                &ws.media_base_url,
                                &bsky,
                                &pal,
                                lang,
                                cx,
                            ),
                            BskyGroupedNotificationRow::Individual(n) => {
                                render_notification_row(n, &ws.media_base_url, &bsky, &pal, lang, cx)
                            }
                        })),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_grouped_notification_row(
    idx: usize,
    kind: BskyNotificationGroupKind,
    subject_key: String,
    actor_names: Vec<String>,
    actor_handles: Vec<String>,
    actor_kinds: Vec<ActorKind>,
    count: usize,
    is_read: bool,
    latest_at_ms: i64,
    preview: String,
    first_notif: CommunityNotificationDto,
    base_url: &str,
    bsky: &BlueskyPalette,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let (icon, icon_color, verb) = match kind {
        BskyNotificationGroupKind::Like => (
            IconName::HeartReaction,
            bsky.like_pink,
            tr_str(lang, "喜欢了你的帖子", "liked your post"),
        ),
        BskyNotificationGroupKind::Repost => (
            IconName::Repost,
            bsky.positive_500,
            tr_str(lang, "转发了你的帖子", "reposted your post"),
        ),
        BskyNotificationGroupKind::Follow => (
            IconName::ContactsUsers,
            bsky.primary_500,
            tr_str(lang, "关注了你", "followed you"),
        ),
    };
    let time_str = format_relative_time(latest_at_ms, lang);
    let summary_actors = if count <= 1 {
        actor_names
            .first()
            .cloned()
            .unwrap_or_else(|| first_notif.actor_display_name.clone())
    } else if count == 2 {
        let a = actor_names.first().map(String::as_str).unwrap_or("Someone");
        let b = actor_names.get(1).map(String::as_str).unwrap_or("1 other");
        format!("{a} and {b}")
    } else {
        let a = actor_names.first().map(String::as_str).unwrap_or("Someone");
        let others = count.saturating_sub(1);
        if lang.starts_with("zh") {
            format!("{a} 等 {count} 人")
        } else {
            format!("{a} and {others} others")
        }
    };
    let max_avatars = 6usize;
    let overflow = actor_names.len().saturating_sub(max_avatars);
    let jump_notif = first_notif.clone();
    let mark_id = first_notif.notif_id.clone();
    let hover_bg = rgb(bsky.bg_contrast_25);

    div()
        .id(SharedString::from(format!(
            "notif-group-{idx}-{kind:?}-{subject_key}"
        )))
        .cursor_pointer()
        .px(px(14.0))
        .py(px(11.0))
        .bg(if is_read {
            rgb(bsky.bg)
        } else {
            rgb(bsky.primary_50)
        })
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_start()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_notification_target(jump_notif.clone(), cx);
            }),
        )
        .child(
            div()
                .w(px(34.0))
                .pt(px(2.0))
                .flex()
                .justify_end()
                .child(tg_icon(icon, 20.0, icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                // Stacked 32px actor avatars + "+N" overflow badge
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .children(
                            actor_names
                                .iter()
                                .take(max_avatars)
                                .enumerate()
                                .map(|(i, name)| {
                                    let handle = actor_handles
                                        .get(i)
                                        .map(String::as_str)
                                        .unwrap_or("actor");
                                    let akind = actor_kinds
                                        .get(i)
                                        .copied()
                                        .unwrap_or(ActorKind::Human);
                                    render_bsky_user_avatar(
                                        handle,
                                        name,
                                        akind,
                                        BskyAvatarKind::User,
                                        None,
                                        if akind.is_bot_like() { "blob" } else { "classic" },
                                        if akind.is_bot_like() { "violet" } else { "blue" },
                                        32.0,
                                        false,
                                        false,
                                        base_url,
                                        bsky,
                                        pal,
                                    )
                                }),
                        )
                        .when(overflow > 0, |row| {
                            row.child(
                                div()
                                    .px(px(7.0))
                                    .py(px(3.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.bg_contrast_50))
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(format!("+{overflow}")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .when(!is_read, |row| {
                            row.child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500)),
                            )
                        })
                        .child(
                            div()
                                .text_size(bsky.fs(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(summary_actors),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(13.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(verb),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child(format!("· {time_str}")),
                        ),
                )
                .when(!preview.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(bsky.fs(12.5))
                            .text_color(rgb(bsky.text_contrast_medium))
                            .child(preview),
                    )
                }),
        )
        .when(!is_read, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!(
                        "notif-group-mark-read-{}",
                        first_notif.notif_id
                    )))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_50))
                    .text_size(bsky.fs(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.primary_500))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.mark_single_notification_read(mark_id.clone(), cx);
                        }),
                    )
                    .child(tr_str(lang, "已读", "Read")),
            )
        })
}

fn render_notification_row(
    notif: CommunityNotificationDto,
    base_url: &str,
    bsky: &BlueskyPalette,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let (icon, icon_color, verb) = notif_kind_meta(notif.kind, bsky, lang);
    let jump_notif = notif.clone();
    let mark_id = notif.notif_id.clone();
    let is_read = notif.is_read;
    let time_str = format_relative_time(notif.created_at_ms, lang);
    let avatar_shape = if notif.actor_kind.is_bot_like() {
        "blob"
    } else {
        "classic"
    };
    let avatar_color = if notif.actor_kind.is_bot_like() {
        "violet"
    } else {
        "blue"
    };
    let hover_bg = rgb(bsky.bg_contrast_25);

    div()
        .id(SharedString::from(format!("notif-row-{}", notif.notif_id)))
        .cursor_pointer()
        .px(px(14.0))
        .py(px(11.0))
        .bg(if is_read {
            rgb(bsky.bg)
        } else {
            rgb(bsky.primary_50)
        })
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_start()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_notification_target(jump_notif.clone(), cx);
            }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .child(render_bsky_user_avatar(
                    &notif.actor_id,
                    &notif.actor_display_name,
                    notif.actor_kind,
                    BskyAvatarKind::User,
                    None,
                    avatar_shape,
                    avatar_color,
                    34.0,
                    false,
                    false,
                    base_url,
                    bsky,
                    pal,
                ))
                .child(tg_icon(icon, 13.0, icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .when(!is_read, |row| {
                            row.child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(rgb(bsky.primary_500)),
                            )
                        })
                        .child(
                            div()
                                .text_size(bsky.fs(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(notif.actor_display_name.clone()),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(12.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("@{}", notif.actor_handle)),
                        )
                        .child(render_bsky_profile_badges(
                            &notif.actor_id,
                            &notif.actor_handle,
                            notif.actor_kind,
                            VerifiedTier::None,
                            false,
                            notif.actor_kind.is_bot_like(),
                            None,
                            None,
                            bsky,
                            lang,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(bsky.fs(12.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(verb),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child(format!("· {time_str}")),
                        ),
                )
                .when(!notif.preview_text.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(bsky.fs(13.0))
                            .text_color(rgb(bsky.text))
                            .child(notif.preview_text.clone()),
                    )
                }),
        )
        .when(!is_read, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!(
                        "notif-mark-read-{}",
                        notif.notif_id
                    )))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_50))
                    .text_size(bsky.fs(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.primary_500))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.mark_single_notification_read(mark_id.clone(), cx);
                        }),
                    )
                    .child(tr_str(lang, "标为已读", "Mark Read")),
            )
        })
}

