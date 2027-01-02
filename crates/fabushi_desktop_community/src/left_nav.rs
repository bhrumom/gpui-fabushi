//! Bluesky `LeftNav` (`240px` full / `80px` minimal) & `<800px` Compact Top Nav Bar (`BSKY-F21`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_client::CommunityRuntimeMode;
use fabushi_proto::community_contracts::{ActorKind, FeedTab};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};

use super::shared_widgets::{
    format_bsky_badge_count, render_bsky_butterfly_mark, render_bsky_profile_badges,
    render_bsky_user_avatar, BlueskyPalette, BlueskyThemeMode, BskyAvatarKind,
};
use super::state::{
    CommunityPopover, CommunityRoute, CommunityWorkspaceAction,
};
use super::workspace::CommunityWorkspace;

pub const BSKY_LEFT_NAV_STANDARD_WIDTH_PX: f32 = 240.0;
pub const BSKY_LEFT_NAV_MINIMAL_WIDTH_PX: f32 = 80.0;
pub const BSKY_LEFT_NAV_ITEMS_COUNT: usize = 10;
pub const BSKY_PROFILE_CARD_AVATAR_PX: f32 = 48.0;
pub const BSKY_COMPOSE_CTA_TEXT: &str = "New post";
pub const BSKY_COMPOSE_MINIMAL_PX: f32 = 48.0;

#[allow(clippy::too_many_arguments)]
fn render_bsky_nav_item(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    is_active: bool,
    badge: u32,
    show_home_dot: bool,
    minimal: bool,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
    on_click: impl Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>) + 'static,
) -> Stateful<Div> {
    let hover_bg = rgb(bsky.bg_contrast_25);
    let icon_color = if is_active {
        bsky.text
    } else {
        bsky.text_contrast_high
    };
    let text_color = if is_active {
        bsky.text
    } else {
        bsky.text_contrast_high
    };
    let primary_500 = bsky.primary_500;

    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(if minimal { 8.0 } else { 12.0 }))
        .py(px(if minimal { 8.0 } else { 9.0 }))
        .rounded_full()
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .when(minimal, |el| el.justify_center())
        .when(!minimal, |el| el.justify_between().gap(px(8.0)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .relative()
                        .w(px(28.0))
                        .h(px(28.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(icon, 22.0, icon_color))
                        .when(show_home_dot, |ico| {
                            ico.child(
                                div()
                                    .absolute()
                                    .top(px(1.0))
                                    .right(px(1.0))
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded_full()
                                    .bg(rgb(primary_500)),
                            )
                        })
                        .when(minimal && badge > 0, |ico| {
                            ico.child(
                                div()
                                    .absolute()
                                    .top(px(-2.0))
                                    .right(px(-4.0))
                                    .min_w(px(16.0))
                                    .h(px(16.0))
                                    .px(px(4.0))
                                    .rounded_full()
                                    .bg(rgb(primary_500))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(format_bsky_badge_count(badge)),
                            )
                        }),
                )
                .when(!minimal, |row| {
                    row.child(
                        div()
                            .truncate()
                            .text_size(bsky.fs(18.8))
                            .font_weight(if is_active {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgb(text_color))
                            .child(label),
                    )
                }),
        )
        .when(!minimal && badge > 0, |el| {
            el.child(
                div()
                    .min_w(px(20.0))
                    .h(px(20.0))
                    .px(px(6.0))
                    .rounded_full()
                    .bg(rgb(primary_500))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(bsky.fs(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(format_bsky_badge_count(badge)),
            )
        })
}

fn render_profile_card_switcher(
    ws: &CommunityWorkspace,
    minimal: bool,
    bsky: &BlueskyPalette,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let lang = ws.language_id.as_str();
    let base_url = ws.media_base_url.clone();
    let hover_bg = rgb(bsky.bg_contrast_25);
    let active_actor = ws.state.active_actor().cloned();
    let (aid, dname, handle, kind, avatar_id, shape, color, vtier, bbadge, bmodel) =
        match active_actor {
            Some(a) => (
                a.actor_id,
                a.display_name,
                a.handle,
                a.actor_kind,
                a.avatar_media_id,
                a.avatar_shape,
                a.avatar_color,
                a.verified_tier,
                a.bot_badge,
                a.bot_model,
            ),
            None => (
                String::new(),
                tr_str(lang, "切换身份", "Account").to_string(),
                String::new(),
                ActorKind::Human,
                None,
                "classic".to_string(),
                String::new(),
                fabushi_proto::community_contracts::VerifiedTier::None,
                None,
                None,
            ),
        };

    div()
        .id("community-act-as-btn")
        .cursor_pointer()
        .w_full()
        .p(px(if minimal { 6.0 } else { 8.0 }))
        .rounded_full()
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .when(minimal, |el| el.justify_center())
        .when(!minimal, |el| el.gap(px(10.0)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_popover(CommunityPopover::IdentitySwitcher, cx);
            }),
        )
        .child(render_bsky_user_avatar(
            &aid,
            &dname,
            kind,
            BskyAvatarKind::User,
            avatar_id.as_deref(),
            &shape,
            &color,
            BSKY_PROFILE_CARD_AVATAR_PX,
            false,
            false,
            &base_url,
            bsky,
            pal,
        ))
        .when(!minimal, |row| {
            row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(bsky.fs(13.1))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(dname),
                            )
                            .child(render_bsky_profile_badges(
                                &aid,
                                &handle,
                                kind,
                                vtier,
                                false,
                                kind.is_bot_like(),
                                bbadge.as_deref(),
                                bmodel.as_deref(),
                                bsky,
                                lang,
                                cx,
                            )),
                    )
                    .when(!handle.is_empty(), |col| {
                        col.child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(11.3))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("@{handle}")),
                        )
                    }),
            )
            .child(tg_icon(IconName::MoreVertical, 14.0, bsky.text_contrast_medium))
        })
}

/// Renders the Bluesky `240px` (full) or `80px` (minimal) Desktop `LeftNav`.
pub fn render_left_nav(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let route = ws.state.route.clone();
    let unread = ws.state.unread_notifications;
    let has_home_dot = ws.state.bsky_has_new_posts || ws.state.pending_ws_new_posts > 0;
    let minimal = ws.state.bsky_last_layout.left_nav_minimal;
    let nav_w = if minimal {
        BSKY_LEFT_NAV_MINIMAL_WIDTH_PX
    } else {
        BSKY_LEFT_NAV_STANDARD_WIDTH_PX
    };
    let active_handle = ws
        .state
        .active_actor()
        .map(|a| a.handle.clone())
        .unwrap_or_default();
    let active_linked_uid = ws
        .state
        .active_actor()
        .and_then(|a| a.linked_user_id);
    let is_online = ws.state.runtime_mode == CommunityRuntimeMode::Online;
    let joined_communities: Vec<_> = ws
        .state
        .communities
        .iter()
        .filter(|c| c.is_joined)
        .take(6)
        .cloned()
        .collect();
    let pinned_lists: Vec<_> = ws
        .state
        .lists
        .iter()
        .filter(|l| l.is_pinned)
        .take(4)
        .cloned()
        .collect();
    let hover_bg = rgb(bsky.bg_contrast_25);

    let profile_nav_handle = active_handle.clone();
    let compose_active_handle = active_handle.clone();

    div()
        .id("community-left-nav")
        .w(px(nav_w))
        .flex_shrink_0()
        .h_full()
        .overflow_hidden()
        .bg(rgb(bsky.bg))
        .flex()
        .flex_col()
        .justify_between()
        .child(
            div()
                .id("community-left-nav-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&ws.left_nav_scroll_handle)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .px(px(if minimal { 8.0 } else { 14.0 }))
                        .pt(px(12.0))
                        .pb(px(8.0))
                        .gap(px(2.0))
                        // 48px Bluesky ProfileCard Human <-> AI Bot account switcher
                        .child(render_profile_card_switcher(ws, minimal, &bsky, &pal, cx))
                        // 10 Authentic Bluesky Navigation Links
                        .child(render_bsky_nav_item(
                            "community-nav-feed",
                            IconName::CommunityGlobe,
                            tr_str(lang, "主页", "Home"),
                            matches!(route, CommunityRoute::Feed | CommunityRoute::CustomFeed { .. }),
                            0,
                            has_home_dot,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| {
                                if matches!(this.state.route, CommunityRoute::Feed) {
                                    this.soft_reset_active_feed(cx);
                                } else {
                                    this.replace_route(CommunityRoute::Feed, cx);
                                }
                            },
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-explore",
                            IconName::Search,
                            tr_str(lang, "探索", "Explore"),
                            matches!(route, CommunityRoute::Explore { .. } | CommunityRoute::Hashtag(_)),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::Explore { initial_query: None }, cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-notifications",
                            IconName::ChannelMegaphone,
                            tr_str(lang, "通知", "Notifications"),
                            matches!(route, CommunityRoute::Notifications),
                            unread,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::Notifications, cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-chat",
                            IconName::FolderChat,
                            tr_str(lang, "私信", "Chat"),
                            false,
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            move |this, cx| {
                                if let Some(uid) = active_linked_uid {
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenDmWithActor {
                                            linked_user_id: uid,
                                        },
                                        cx,
                                    );
                                } else {
                                    let l = this.language_id.clone();
                                    this.emit_action(
                                        CommunityWorkspaceAction::ShowToast {
                                            text: tr_str(
                                                &l,
                                                "按 ⌘⇧C 可随时返回 Fabushi 私信",
                                                "Press ⌘⇧C anytime to return to Fabushi Chats",
                                            )
                                            .to_string(),
                                            is_error: false,
                                        },
                                        cx,
                                    );
                                }
                            },
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-feeds",
                            IconName::SparkleAlgo,
                            tr_str(lang, "信息流", "Feeds"),
                            matches!(route, CommunityRoute::FeedsDirectory | CommunityRoute::SavedFeeds),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::FeedsDirectory, cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-lists",
                            IconName::FileDoc,
                            tr_str(lang, "列表", "Lists"),
                            matches!(route, CommunityRoute::Lists),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::Lists, cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-bookmarks",
                            IconName::Bookmark,
                            tr_str(lang, "收藏", "Saved"),
                            matches!(route, CommunityRoute::Bookmarks | CommunityRoute::BookmarksLists),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::Bookmarks, cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-profile",
                            IconName::ContactsUsers,
                            tr_str(lang, "个人资料", "Profile"),
                            matches!(route, CommunityRoute::ActorProfile(_)),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            move |this, cx| {
                                let target = if profile_nav_handle.is_empty() {
                                    "me".to_string()
                                } else {
                                    profile_nav_handle.clone()
                                };
                                this.open_actor_profile(target, cx);
                            },
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-mod",
                            IconName::ShieldMod,
                            tr_str(lang, "审核安全", "Moderation"),
                            matches!(
                                route,
                                CommunityRoute::ModQueue(_)
                                    | CommunityRoute::ModerationSettings
                                    | CommunityRoute::OzoneConsole
                            ),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::ModQueue(None), cx),
                        ))
                        .child(render_bsky_nav_item(
                            "community-nav-settings",
                            IconName::SettingsGear,
                            tr_str(lang, "设置与 Bot", "Settings"),
                            matches!(route, CommunityRoute::AtprotoSettings | CommunityRoute::BotStudio),
                            0,
                            false,
                            minimal,
                            &bsky,
                            cx,
                            |this, cx| this.navigate_to(CommunityRoute::BotStudio, cx),
                        ))
                        // Primary Blue Pill "New post" CTA (48x48px circle in minimal mode)
                        .child(
                            div()
                                .w_full()
                                .pt(px(8.0))
                                .pb(px(6.0))
                                .flex()
                                .when(minimal, |el| el.justify_center())
                                .child(
                                    div()
                                        .id("community-new-post-cta")
                                        .cursor_pointer()
                                        .when(minimal, |btn| {
                                            btn.w(px(BSKY_COMPOSE_MINIMAL_PX))
                                                .h(px(BSKY_COMPOSE_MINIMAL_PX))
                                        })
                                        .when(!minimal, |btn| btn.px(px(20.0)).h(px(42.0)))
                                        .rounded_full()
                                        .bg(rgb(bsky.primary_500))
                                        .hover({
                                            let ph = rgb(bsky.primary_hover);
                                            move |s| s.bg(ph)
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(7.0))
                                        .text_size(bsky.fs(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let cur_slug = match &this.state.route {
                                                    CommunityRoute::CommunityPage(s) => Some(s.clone()),
                                                    _ => None,
                                                };
                                                let profile_mention = match &this.state.route {
                                                    CommunityRoute::ActorProfile(h)
                                                        if !h.is_empty()
                                                            && !h.eq_ignore_ascii_case(
                                                                &compose_active_handle,
                                                            ) =>
                                                    {
                                                        Some(format!("@{} ", h.trim_start_matches('@')))
                                                    }
                                                    _ => None,
                                                };
                                                this.open_composer_modal(cur_slug, cx);
                                                if let Some(prefix) = profile_mention {
                                                    if this.state.composer.body.trim().is_empty() {
                                                        this.state.composer.body = prefix;
                                                        cx.notify();
                                                    }
                                                }
                                            }),
                                        )
                                        .child(tg_icon(IconName::ComposePen, 16.0, 0xFFFFFF))
                                        .when(!minimal, |btn| {
                                            btn.child(tr_str(lang, "发布新帖", BSKY_COMPOSE_CTA_TEXT))
                                        }),
                                ),
                        )
                        // Joined Communities + Pinned Lists (shown in full 240px mode)
                        .when(
                            !minimal && (!joined_communities.is_empty() || !pinned_lists.is_empty()),
                            |col| {
                                col.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .pt(px(6.0))
                                        .border_t_1()
                                        .border_color(rgb(bsky.border_contrast_low))
                                        .when(!joined_communities.is_empty(), |inner| {
                                            inner
                                                .child(
                                                    div()
                                                        .px(px(8.0))
                                                        .py(px(4.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(bsky.fs(10.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(rgb(bsky.text_contrast_low))
                                                                .child(tr_str(lang, "社区 (c/)", "COMMUNITIES")),
                                                        )
                                                        .child(
                                                            div()
                                                                .id("left-nav-create-community-btn")
                                                                .cursor_pointer()
                                                                .px(px(6.0))
                                                                .py(px(1.5))
                                                                .rounded_full()
                                                                .bg(rgb(bsky.primary_50))
                                                                .hover(move |s| s.bg(hover_bg))
                                                                .text_size(bsky.fs(10.5))
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(rgb(bsky.primary_500))
                                                                .on_mouse_down(
                                                                    MouseButton::Left,
                                                                    cx.listener(|this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        this.open_create_community_modal(cx);
                                                                    }),
                                                                )
                                                                .child(tr_str(lang, "+ 新建", "+ New")),
                                                        ),
                                                )
                                                .children(joined_communities.into_iter().map(|c| {
                                                    let slug = c.slug.clone();
                                                    let row_id =
                                                        SharedString::from(format!("left-nav-comm-{}", c.slug));
                                                    let active =
                                                        route == CommunityRoute::CommunityPage(c.slug.clone());
                                                    div()
                                                        .id(row_id)
                                                        .cursor_pointer()
                                                        .px(px(8.0))
                                                        .py(px(5.0))
                                                        .rounded(px(8.0))
                                                        .when(active, |el| el.bg(rgb(bsky.primary_50)))
                                                        .hover(move |s| s.bg(hover_bg))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(7.0))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.navigate_to(
                                                                    CommunityRoute::CommunityPage(slug.clone()),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                        .child(
                                                            div().text_size(bsky.fs(12.5)).child(
                                                                if c.icon_emoji.trim().is_empty() {
                                                                    "🌐".to_string()
                                                                } else {
                                                                    c.icon_emoji.clone()
                                                                },
                                                            ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .truncate()
                                                                .text_size(bsky.fs(12.5))
                                                                .text_color(rgb(if active {
                                                                    bsky.primary_500
                                                                } else {
                                                                    bsky.text_contrast_high
                                                                }))
                                                                .child(format!("c/{}", c.slug)),
                                                        )
                                                }))
                                        })
                                        .when(!pinned_lists.is_empty(), |inner| {
                                            inner.children(pinned_lists.into_iter().map(|list| {
                                                let lid = list.list_id.clone();
                                                let row_id = SharedString::from(format!(
                                                    "left-nav-list-{}",
                                                    list.list_id
                                                ));
                                                let active = route == CommunityRoute::Feed
                                                    && ws.state.active_tab
                                                        == FeedTab::List(list.list_id.clone());
                                                div()
                                                    .id(row_id)
                                                    .cursor_pointer()
                                                    .px(px(8.0))
                                                    .py(px(5.0))
                                                    .rounded(px(8.0))
                                                    .when(active, |el| el.bg(rgb(bsky.primary_50)))
                                                    .hover(move |s| s.bg(hover_bg))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.select_feed_tab(
                                                                FeedTab::List(lid.clone()),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tg_icon(
                                                        IconName::FileDoc,
                                                        12.0,
                                                        bsky.text_contrast_medium,
                                                    ))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .truncate()
                                                            .text_size(bsky.fs(12.5))
                                                            .text_color(rgb(if active {
                                                                bsky.primary_500
                                                            } else {
                                                                bsky.text_contrast_high
                                                            }))
                                                            .child(list.name.clone()),
                                                    )
                                            }))
                                        }),
                                )
                            },
                        ),
                ),
        )
        // Bottom sticky Light/Dim/Dark ALF theme cycler + Online/Local Relay status
        .child(render_bsky_left_nav_footer(is_online, minimal, &bsky, lang, cx))
        .into_any_element()
}

fn render_bsky_left_nav_footer(
    is_online: bool,
    minimal: bool,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let status_dot_color = if is_online { bsky.positive_500 } else { 0xF59E0B };
    let status_label = if is_online {
        tr_str(lang, "ATProto 在线", "ATProto Live")
    } else {
        tr_str(lang, "本地离线", "Local Mode")
    };
    let (theme_icon, theme_label) = match bsky.mode {
        BlueskyThemeMode::Light => (IconName::SunDay, tr_str(lang, "浅色 Light", "Light")),
        BlueskyThemeMode::Dim => (IconName::NightMoon, tr_str(lang, "暗蓝 Dim", "Dim")),
        BlueskyThemeMode::Dark => (IconName::NightMoon, tr_str(lang, "纯黑 Dark", "Dark")),
    };
    let hover_bg = rgb(bsky.bg_contrast_50);

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(if minimal { 8.0 } else { 14.0 }))
        .py(px(10.0))
        .border_t_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .id("bsky-left-nav-theme-cycle")
                .cursor_pointer()
                .w_full()
                .px(px(if minimal { 0.0 } else { 10.0 }))
                .py(px(6.0))
                .rounded_full()
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.cycle_bsky_theme(cx);
                    }),
                )
                .child(tg_icon(theme_icon, 13.0, bsky.text_contrast_high))
                .when(!minimal, |row| {
                    row.child(
                        div()
                            .text_size(bsky.fs(11.3))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(bsky.text_contrast_high))
                            .child(theme_label),
                    )
                }),
        )
        .when(!minimal, |col| {
            col.child(
                div()
                    .px(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(rgb(status_dot_color)),
                            )
                            .child(
                                div()
                                    .text_size(bsky.fs(10.5))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(status_label),
                            ),
                    )
                    .child(
                        div()
                            .text_size(bsky.fs(10.0))
                            .text_color(rgb(bsky.text_contrast_low))
                            .child("⌘⇧C"),
                    ),
            )
        })
}

/// Compact Bluesky navigation header rendered in 1-column narrow viewports (`<800px`).
pub fn render_compact_top_nav(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let route = ws.state.route.clone();
    let unread = ws.state.unread_notifications;
    let active_actor = ws.state.active_actor().cloned();
    let base_url = ws.media_base_url.clone();
    let hover_bg = rgb(bsky.bg_contrast_25);

    let chip = |id: &'static str,
                icon: IconName,
                label: &'static str,
                active: bool,
                badge: u32,
                on_click: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>| {
        div()
            .id(id)
            .cursor_pointer()
            .px(px(9.0))
            .py(px(5.0))
            .rounded_full()
            .when(active, |el| el.bg(rgb(bsky.primary_50)))
            .hover(move |s| s.bg(hover_bg))
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    on_click(this, cx);
                }),
            )
            .child(tg_icon(
                icon,
                14.0,
                if active { bsky.primary_500 } else { bsky.text_contrast_medium },
            ))
            .child(
                div()
                    .text_size(bsky.fs(11.5))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .text_color(rgb(if active { bsky.primary_500 } else { bsky.text_contrast_high }))
                    .child(label),
            )
            .when(badge > 0, |el| {
                el.child(
                    div()
                        .px(px(5.0))
                        .rounded_full()
                        .bg(rgb(bsky.primary_500))
                        .text_size(px(9.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(format_bsky_badge_count(badge)),
                )
            })
    };

    div()
        .id("community-compact-top-nav")
        .w_full()
        .flex_shrink_0()
        .bg(rgb(bsky.bg))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        // Row 1: Mobile Bluesky header (avatar left, 28px butterfly center, Algo / # Feeds right)
        .child(
            div()
                .w_full()
                .h(px(48.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .w(px(68.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_start()
                        .child(
                            div()
                                .id("compact-act-as-btn")
                                .cursor_pointer()
                                .rounded_full()
                                .hover(move |s| s.bg(hover_bg))
                                .p(px(2.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_popover(CommunityPopover::IdentitySwitcher, cx);
                                    }),
                                )
                                .child(match active_actor {
                                    Some(a) => render_bsky_user_avatar(
                                        &a.actor_id,
                                        &a.display_name,
                                        a.actor_kind,
                                        BskyAvatarKind::User,
                                        a.avatar_media_id.as_deref(),
                                        &a.avatar_shape,
                                        &a.avatar_color,
                                        28.0,
                                        false,
                                        false,
                                        &base_url,
                                        &bsky,
                                        &pal,
                                    ),
                                    None => render_bsky_user_avatar(
                                        "",
                                        "",
                                        ActorKind::Human,
                                        BskyAvatarKind::User,
                                        None,
                                        "classic",
                                        "",
                                        28.0,
                                        false,
                                        false,
                                        &base_url,
                                        &bsky,
                                        &pal,
                                    ),
                                }),
                        ),
                )
                .child(
                    div()
                        .id("compact-bsky-butterfly-reset")
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if matches!(this.state.route, CommunityRoute::Feed) {
                                    this.soft_reset_active_feed(cx);
                                } else {
                                    this.replace_route(CommunityRoute::Feed, cx);
                                }
                            }),
                        )
                        .child(render_bsky_butterfly_mark(28.0, bsky.primary_500)),
                )
                .child(
                    div()
                        .w(px(68.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("community-algo-tuner-btn")
                                .cursor_pointer()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded_full()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.algo_draft = this.state.algo_prefs.clone();
                                        this.toggle_popover(CommunityPopover::AlgoTuner, cx);
                                    }),
                                )
                                .child(tg_icon(
                                    IconName::SparkleAlgo,
                                    15.0,
                                    bsky.text_contrast_medium,
                                )),
                        )
                        .child(
                            div()
                                .id("compact-feeds-hash-btn")
                                .cursor_pointer()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded_full()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(bsky.fs(16.9))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.navigate_to(CommunityRoute::FeedsDirectory, cx);
                                    }),
                                )
                                .child("#"),
                        ),
                ),
        )
        // Row 2: Compact Bluesky nav strip
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .pb(px(7.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(4.0))
                .child(chip(
                    "compact-nav-feed",
                    IconName::CommunityGlobe,
                    tr_str(lang, "主页", "Home"),
                    matches!(route, CommunityRoute::Feed),
                    0,
                    Box::new(|this, cx| this.replace_route(CommunityRoute::Feed, cx)),
                ))
                .child(chip(
                    "compact-nav-explore",
                    IconName::Search,
                    tr_str(lang, "探索", "Explore"),
                    matches!(route, CommunityRoute::Explore { .. }),
                    0,
                    Box::new(|this, cx| {
                        this.navigate_to(CommunityRoute::Explore { initial_query: None }, cx)
                    }),
                ))
                .child(chip(
                    "compact-nav-notifs",
                    IconName::ChannelMegaphone,
                    tr_str(lang, "通知", "Notifs"),
                    matches!(route, CommunityRoute::Notifications),
                    unread,
                    Box::new(|this, cx| this.navigate_to(CommunityRoute::Notifications, cx)),
                ))
                .child(chip(
                    "compact-nav-bookmarks",
                    IconName::Bookmark,
                    tr_str(lang, "收藏", "Saved"),
                    matches!(route, CommunityRoute::Bookmarks | CommunityRoute::BookmarksLists),
                    0,
                    Box::new(|this, cx| this.navigate_to(CommunityRoute::Bookmarks, cx)),
                ))
                .child(chip(
                    "compact-nav-mod",
                    IconName::ShieldMod,
                    tr_str(lang, "审核", "Mod"),
                    matches!(route, CommunityRoute::ModQueue(_)),
                    0,
                    Box::new(|this, cx| this.navigate_to(CommunityRoute::ModQueue(None), cx)),
                ))
                .child(
                    div()
                        .id("compact-new-post-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(rgb(bsky.primary_500))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let cur_slug = match &this.state.route {
                                    CommunityRoute::CommunityPage(s) => Some(s.clone()),
                                    _ => None,
                                };
                                this.open_composer_modal(cur_slug, cx);
                            }),
                        )
                        .child(tg_icon(IconName::ComposePen, 12.0, 0xFFFFFF))
                        .child(tr_str(lang, "发帖", "Post")),
                ),
        )
        .into_any_element()
}
