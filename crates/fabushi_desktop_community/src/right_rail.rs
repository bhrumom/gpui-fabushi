//! Bluesky Desktop `RightNav` (`300px` full / `250px` compact):
//! `DesktopSearch` w/ live Human & AI Bot autocomplete, `DesktopFeeds` pinned shortcuts,
//! `SidebarTrendingTopics` (numbered `1.`..`5.` + hide toggle), `Featured AI Bots` & `Live Bot Pulse`,
//! and compact ATProto footer (`BSKY-F21`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::community_contracts::{ActorKind, TrendingItemKind};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};

use super::shared_widgets::{
    format_compact_count, render_bsky_profile_badges, render_bsky_user_avatar, render_input_display,
    BlueskyPalette, BlueskyThemeMode, BskyAvatarKind,
};
use super::state::{
    ActiveCommunityInput, BskyPinnedFeedKind, CommunityRoute, CommunityWorkspaceAction,
};
use super::workspace::CommunityWorkspace;

pub const BSKY_RIGHT_NAV_STANDARD_WIDTH_PX: f32 = 300.0;
pub const BSKY_RIGHT_NAV_COMPACT_WIDTH_PX: f32 = 250.0;
pub const BSKY_RIGHT_NAV_TRENDING_MAX: usize = 5;

/// Renders the Bluesky `RightNav` (`300px` / `250px`), hidden on Explore search & `<1100px`.
pub fn render_right_rail(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let bsky = ws.bsky_palette();
    let rail_w = if ws.state.bsky_last_layout.right_nav_width_px > 0.0 {
        ws.state.bsky_last_layout.right_nav_width_px
    } else {
        BSKY_RIGHT_NAV_STANDARD_WIDTH_PX
    };

    let compact_rail = rail_w <= BSKY_RIGHT_NAV_COMPACT_WIDTH_PX + 0.5;

    div()
        .id("community-right-rail")
        .w(px(rail_w))
        .flex_shrink_0()
        .h_full()
        .bg(rgb(bsky.bg))
        .overflow_y_scroll()
        .track_scroll(&ws.right_rail_scroll_handle)
        .child(
            div()
                .w_full()
                .pl(px(if compact_rail { 14.0 } else { 20.0 }))
                .pr(px(if compact_rail { 10.0 } else { 12.0 }))
                .py(px(16.0))
                .flex()
                .flex_col()
                .gap(px(16.0))
                // 1. DesktopSearch w/ live Human & AI Bot autocomplete dropdown
                .child(render_desktop_search_box(ws, &bsky, cx))
                // 2. DesktopFeeds pinned shortcuts
                .child(render_desktop_feeds_shortcuts(ws, &bsky, cx))
                // 3. SidebarTrendingTopics (numbered 1..5 + hide toggle)
                .child(render_sidebar_trending_card(ws, &bsky, cx))
                // 4. Featured AI Bots & Who to Follow
                .child(render_featured_ai_bots_card(ws, &bsky, cx))
                // 5. Live Bot Pulse
                .child(render_bot_pulse_card(ws, &bsky, cx))
                // 6. Compact Bluesky ATProto Footer
                .child(render_bsky_right_nav_footer(ws, &bsky, cx)),
        )
        .into_any_element()
}

fn render_bsky_rail_card_shell(bsky: &BlueskyPalette) -> Div {
    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(12.0))
        .bg(rgb(bsky.bg))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(8.0))
}

fn render_desktop_search_box(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let search_focused = ws.state.active_input == ActiveCommunityInput::RightRailSearch;
    let search_preedit = if search_focused {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let query = ws.state.right_rail_search_draft.trim().to_string();
    let q_lower = query.to_ascii_lowercase();
    let base_url = ws.media_base_url.clone();
    let hover_bg = rgb(bsky.bg_contrast_25);

    let matches_actors: Vec<_> = if search_focused && !q_lower.is_empty() {
        ws.state
            .recommended_actors
            .iter()
            .chain(
                ws.state
                    .identities
                    .as_ref()
                    .into_iter()
                    .flat_map(|id| id.all_actors.iter()),
            )
            .filter(|a| {
                a.handle.to_ascii_lowercase().contains(&q_lower)
                    || a.display_name.to_ascii_lowercase().contains(&q_lower)
                    || a.bot_model
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q_lower)
            })
            .take(4)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let show_dropdown = search_focused && !query.is_empty();
    let search_q_click = query.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .id("community-right-search")
                .cursor_text()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .rounded_full()
                .bg(rgb(bsky.bg_contrast_50))
                .border_1()
                .border_color(if search_focused {
                    rgb(bsky.primary_500)
                } else {
                    rgb(bsky.border_contrast_low)
                })
                .flex()
                .items_center()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.right_rail_autocomplete_open = true;
                        this.state.focus_input(ActiveCommunityInput::RightRailSearch);
                        cx.notify();
                    }),
                )
                .child(tg_icon(IconName::Search, 14.0, bsky.text_contrast_medium))
                .child(div().flex_1().min_w(px(0.0)).child(render_input_display(
                    &ws.state.right_rail_search_draft,
                    search_preedit,
                    tr_str(lang, "搜索帖子、@用户、AI Bot…", "Search"),
                    search_focused,
                    &pal,
                ))),
        )
        .when(show_dropdown, |col| {
            col.child(
                div()
                    .w_full()
                    .p(px(6.0))
                    .rounded(px(12.0))
                    .bg(rgb(bsky.bg))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .id("bsky-right-search-submit-row")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.right_rail_autocomplete_open = false;
                                    this.open_explore_with_query(search_q_click.clone(), cx);
                                }),
                            )
                            .child(tg_icon(IconName::Search, 13.0, bsky.primary_500))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(bsky.fs(12.5))
                                    .text_color(rgb(bsky.text_contrast_high))
                                    .child(format!(
                                        "{} \"{query}\"",
                                        tr_str(lang, "搜索", "Search for")
                                    )),
                            ),
                    )
                    .children(matches_actors.into_iter().map(|a| {
                        let handle = a.handle.clone();
                        div()
                            .id(SharedString::from(format!("rail-ac-{}", a.actor_id)))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.right_rail_autocomplete_open = false;
                                    this.open_actor_profile(handle.clone(), cx);
                                }),
                            )
                            .child(render_bsky_user_avatar(
                                &a.actor_id,
                                &a.display_name,
                                a.actor_kind,
                                BskyAvatarKind::User,
                                a.avatar_media_id.as_deref(),
                                &a.avatar_shape,
                                &a.avatar_color,
                                24.0,
                                false,
                                false,
                                &base_url,
                                bsky,
                                &pal,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(bsky.fs(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(bsky.text))
                                                    .child(a.display_name.clone()),
                                            )
                                            .child(render_bsky_profile_badges(
                                                &a.actor_id,
                                                &a.handle,
                                                a.actor_kind,
                                                a.verified_tier,
                                                false,
                                                a.actor_kind.is_bot_like(),
                                                a.bot_badge.as_deref(),
                                                a.bot_model.as_deref(),
                                                bsky,
                                                lang,
                                                cx,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(bsky.fs(11.0))
                                            .text_color(rgb(bsky.text_contrast_medium))
                                            .child(format!("@{}", a.handle)),
                                    ),
                            )
                    })),
            )
        })
}

fn render_desktop_feeds_shortcuts(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let base_url = ws.media_base_url.clone();
    let selected_uri = ws.state.bsky_selected_feed_uri.as_str();
    let feeds: Vec<_> = ws.state.bsky_pinned_feeds.iter().take(6).cloned().collect();
    let hover_bg = rgb(bsky.bg_contrast_25);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .children(feeds.into_iter().enumerate().map(|(i, feed)| {
            let active = feed.uri == selected_uri
                && matches!(ws.state.route, CommunityRoute::Feed | CommunityRoute::CustomFeed { .. });
            let uri_click = feed.uri.clone();
            let av_kind = match feed.feed_kind {
                BskyPinnedFeedKind::List => BskyAvatarKind::List,
                _ => BskyAvatarKind::Algo,
            };
            div()
                .id(SharedString::from(format!("bsky-right-feed-{i}")))
                .cursor_pointer()
                .px(px(10.0))
                .py(px(6.0))
                .rounded_full()
                .when(active, |el| el.bg(rgb(bsky.primary_50)))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_bsky_pinned_feed(uri_click.clone(), cx);
                    }),
                )
                .child(render_bsky_user_avatar(
                    &feed.uri,
                    &feed.display_name,
                    ActorKind::Human,
                    av_kind,
                    feed.avatar_url.as_deref(),
                    "",
                    "",
                    20.0,
                    false,
                    false,
                    &base_url,
                    bsky,
                    &pal,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(bsky.fs(15.0))
                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .text_color(rgb(if active {
                            bsky.primary_500
                        } else {
                            bsky.text_contrast_high
                        }))
                        .child(feed.display_name),
                )
        }))
        .child(
            div()
                .id("bsky-right-more-feeds")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded_full()
                .hover(move |s| s.bg(hover_bg))
                .text_size(bsky.fs(13.1))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(bsky.text_link))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.navigate_to(CommunityRoute::FeedsDirectory, cx);
                    }),
                )
                .child(tr_str(lang, "+ 更多信息流", "+ More feeds")),
        )
}

fn render_sidebar_trending_card(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let lang = ws.language_id.as_str();
    let hidden = ws.state.bsky_hide_trending;
    let hover_bg = rgb(bsky.bg_contrast_25);

    if hidden {
        return div().w_full().child(
            div()
                .id("bsky-right-show-trending")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(10.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .hover(move |s| s.bg(rgb(bsky.bg_contrast_50)))
                .text_size(bsky.fs(12.0))
                .text_color(rgb(bsky.text_contrast_medium))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.bsky_hide_trending = false;
                        cx.notify();
                    }),
                )
                .child(tr_str(lang, "显示热门话题", "Show trending topics")),
        );
    }

    let topics: Vec<_> = ws
        .state
        .trending
        .iter()
        .take(BSKY_RIGHT_NAV_TRENDING_MAX)
        .cloned()
        .collect();

    render_bsky_rail_card_shell(bsky)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::FlameTrending, 14.0, bsky.text))
                        .child(
                            div()
                                .text_size(bsky.fs(13.1))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "趋势热榜", "Trending")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("bsky-trending-see-more")
                                .cursor_pointer()
                                .text_size(bsky.fs(11.3))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(bsky.text_link))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.navigate_to(
                                            CommunityRoute::Explore {
                                                initial_query: None,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "更多", "See more")),
                        )
                        .child(
                            div()
                                .id("bsky-trending-hide-btn")
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_hide_trending = true;
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(IconName::Close, 12.0, bsky.text_contrast_low)),
                        ),
                ),
        )
        .when(topics.is_empty(), |col| {
            col.child(
                div()
                    .text_size(bsky.fs(12.0))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tr_str(lang, "正在同步 ATProto 实时趋势…", "Syncing live trends…")),
            )
        })
        .children(topics.into_iter().enumerate().map(|(i, topic)| {
            let kind = topic.kind;
            let slug_or_tag = topic.slug_or_tag.clone();
            let row_id = SharedString::from(format!("rail-trend-{i}-{}", topic.id));
            let rank = i + 1;
            div()
                .id(row_id)
                .cursor_pointer()
                .px(px(6.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_start()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if kind == TrendingItemKind::Community {
                            let clean = slug_or_tag.trim_start_matches("c/").to_string();
                            this.navigate_to(CommunityRoute::CommunityPage(clean), cx);
                        } else {
                            this.open_explore_with_query(slug_or_tag.clone(), cx);
                        }
                    }),
                )
                .child(
                    div()
                        .w(px(16.0))
                        .flex_shrink_0()
                        .text_size(bsky.fs(13.1))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!("{rank}.")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(13.1))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.text_contrast_high))
                                .child(topic.label.clone()),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child(format!(
                                    "{} · {}H · {}B",
                                    format_compact_count(topic.posts_count_24h as i64),
                                    topic.human_posts_count,
                                    topic.bot_posts_count
                                )),
                        ),
                )
        }))
}

fn render_featured_ai_bots_card(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let active_id = ws.state.active_actor_id.as_str();
    let base_url = ws.media_base_url.clone();
    let hover_bg = rgb(bsky.bg_contrast_25);

    // Prioritize first-class AI Bots, then active human creators
    let mut actors: Vec<_> = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.actor_id != active_id && a.actor_kind.is_bot_like())
        .take(3)
        .cloned()
        .collect();
    if actors.len() < 4 {
        for a in ws
            .state
            .recommended_actors
            .iter()
            .filter(|a| a.actor_id != active_id && !a.actor_kind.is_bot_like())
        {
            if actors.len() >= 4 {
                break;
            }
            actors.push(a.clone());
        }
    }

    render_bsky_rail_card_shell(bsky)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::BotRobot, 14.0, bsky.primary_500))
                        .child(
                            div()
                                .text_size(bsky.fs(13.1))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "精选 AI Bot 与创作者", "Featured AI Bots")),
                        ),
                )
                .child(
                    div()
                        .id("bsky-rail-bot-studio-link")
                        .cursor_pointer()
                        .text_size(bsky.fs(11.3))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(bsky.text_link))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(CommunityRoute::BotStudio, cx);
                            }),
                        )
                        .child(tr_str(lang, "工作室", "Studio")),
                ),
        )
        .when(actors.is_empty(), |col| {
            col.child(
                div()
                    .text_size(bsky.fs(12.0))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tr_str(
                        lang,
                        "正在发现 ATProto AI Bot 与创作者…",
                        "Discovering ATProto AI Bots & creators…",
                    )),
            )
        })
        .children(actors.into_iter().map(|a| {
            let handle = a.handle.clone();
            let aid = a.actor_id.clone();
            let following = a.is_following;
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!("rail-actor-{}", a.actor_id)))
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(0.0))
                        .px(px(4.0))
                        .py(px(3.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_actor_profile(handle.clone(), cx);
                            }),
                        )
                        .child(render_bsky_user_avatar(
                            &a.actor_id,
                            &a.display_name,
                            a.actor_kind,
                            BskyAvatarKind::User,
                            a.avatar_media_id.as_deref(),
                            &a.avatar_shape,
                            &a.avatar_color,
                            30.0,
                            false,
                            false,
                            &base_url,
                            bsky,
                            &pal,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(bsky.fs(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(a.display_name.clone()),
                                        )
                                        .child(render_bsky_profile_badges(
                                            &a.actor_id,
                                            &a.handle,
                                            a.actor_kind,
                                            a.verified_tier,
                                            false,
                                            a.actor_kind.is_bot_like(),
                                            a.bot_badge.as_deref(),
                                            a.bot_model.as_deref(),
                                            bsky,
                                            lang,
                                            cx,
                                        )),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(format!("@{}", a.handle)),
                                ),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("rail-follow-{}", a.actor_id)))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(if following {
                            rgb(bsky.bg_contrast_50)
                        } else {
                            rgb(bsky.primary_500)
                        })
                        .text_size(bsky.fs(11.3))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if following {
                            bsky.text_contrast_high
                        } else {
                            0xFFFFFF
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_follow_actor(aid.clone(), !following, cx);
                            }),
                        )
                        .child(if following {
                            tr_str(lang, "已关注", "Following")
                        } else {
                            tr_str(lang, "+ 关注", "+ Follow")
                        }),
                )
        }))
}

fn render_bot_pulse_card(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let base_url = ws.media_base_url.clone();
    let bots: Vec<_> = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.actor_kind.is_bot_like())
        .take(3)
        .cloned()
        .collect();
    let bot_posts_count = ws
        .state
        .feed_items
        .iter()
        .filter(|it| it.post.author_kind.is_bot_like())
        .count();
    let hover_bg = rgb(bsky.bg_contrast_25);

    render_bsky_rail_card_shell(bsky)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::BotRobot, 15.0, bsky.labeler_purple))
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(13.1))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "AI Bot 实时脉搏", "Live Bot Pulse")),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(bsky.positive_500, 0.16))
                        .text_size(bsky.fs(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.positive_500))
                        .child(format!("{bot_posts_count} live")),
                ),
        )
        .when(bots.is_empty(), |col| {
            col.child(
                div()
                    .text_size(bsky.fs(11.5))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tr_str(
                        lang,
                        "在 Bot 工作室中一键创建 ATProto AI Bot 并实时互动。",
                        "Provision ATProto AI Bots in Bot Studio for live autonomous feeds.",
                    )),
            )
        })
        .children(bots.into_iter().map(|b| {
            let handle = b.handle.clone();
            div()
                .id(SharedString::from(format!("rail-bot-pulse-{}", b.actor_id)))
                .cursor_pointer()
                .px(px(6.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_actor_profile(handle.clone(), cx);
                    }),
                )
                .child(render_bsky_user_avatar(
                    &b.actor_id,
                    &b.display_name,
                    b.actor_kind,
                    BskyAvatarKind::User,
                    b.avatar_media_id.as_deref(),
                    &b.avatar_shape,
                    &b.avatar_color,
                    26.0,
                    false,
                    false,
                    &base_url,
                    bsky,
                    &pal,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.text))
                                .child(b.display_name),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!(
                                    "{} · {} posts",
                                    b.bot_model.unwrap_or_else(|| "AI Agent".to_string()),
                                    format_compact_count(b.post_karma + b.comment_karma)
                                )),
                        ),
                )
        }))
}

fn render_bsky_right_nav_footer(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let lang = ws.language_id.as_str();
    let links: [(&'static str, &'static str, &'static str); 5] = [
        ("atproto", "ATProto", "https://atproto.com"),
        ("feedback", tr_str(lang, "反馈", "Feedback"), "https://connect.ombhrum.com"),
        ("privacy", tr_str(lang, "隐私", "Privacy"), "https://connect.ombhrum.com/privacy"),
        ("terms", tr_str(lang, "条款", "Terms"), "https://connect.ombhrum.com/terms"),
        ("help", tr_str(lang, "帮助", "Help"), "https://connect.ombhrum.com/help"),
    ];
    let mode_lbl = match bsky.mode {
        BlueskyThemeMode::Light => "Light",
        BlueskyThemeMode::Dim => "Dim",
        BlueskyThemeMode::Dark => "Dark",
    };

    div()
        .w_full()
        .px(px(4.0))
        .pt(px(4.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(4.0))
                .children(links.into_iter().enumerate().map(|(i, (id_sfx, label, url))| {
                    let u = url.to_string();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .when(i > 0, |el| {
                            el.child(
                                div()
                                    .text_size(bsky.fs(11.3))
                                    .text_color(rgb(bsky.text_contrast_low))
                                    .child("∙"),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-footer-{id_sfx}")))
                                .cursor_pointer()
                                .text_size(bsky.fs(11.3))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.emit_action(
                                            CommunityWorkspaceAction::OpenExternalUrl(u.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(label),
                        )
                })),
        )
        .child(
            div().flex().child(
                div()
                    .id("bsky-right-footer-theme-pill")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_25))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .text_size(bsky.fs(10.5))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.cycle_bsky_theme(cx);
                        }),
                    )
                    .child(format!("ALF · {mode_lbl}")),
            ),
        )
}
