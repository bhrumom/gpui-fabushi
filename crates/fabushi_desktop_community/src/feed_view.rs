//! Bluesky Home Header, Sticky Pinned Feed `TabBar`, Live Firehose Banner, Floating `LoadLatestBtn`,
//! `NoSavedFeedsOfAnyType` Recovery, `FeedShutdownMsg`, and Inline Quick-Post Stream (`BSKY-F22`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::community_contracts::{
    ActorFilter, ActorKind, AlgoPreferencesDto, AlgoPreset, FeedSort, FeedTab, TimeWindow,
};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};
use fabushi_desktop_ui::modal_surface::macos_popover_surface;

use super::post_card::render_post_card;
use super::shared_widgets::{
    render_bsky_butterfly_mark, render_bsky_user_avatar, render_empty_state, render_input_display,
    render_loading_skeleton, BlueskyPalette, BskyAvatarKind,
};
use super::state::{
    sanitize_unit_f64, ActiveCommunityInput, BlueskyBreakpoint, CommunityPopover, CommunityRoute,
    FeedDensity,
};
use super::workspace::CommunityWorkspace;

pub const BSKY_BUTTERFLY_SIZE_PX: f32 = 28.0;
pub const BSKY_TAB_BAR_WIDTH_PX: f32 = 600.0;
pub const BSKY_TAB_ACTIVE_UNDERLINE_PX: f32 = 3.0;
pub const BSKY_LOAD_LATEST_BTN_PX: f32 = 42.0;

/// Renders the Bluesky centered `600px` (`602px` hairline-bordered) Home Feed Stream.
pub fn render_feed_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let pending_ws = ws.state.pending_ws_new_posts;
    let has_new_posts = pending_ws > 0 || ws.state.bsky_has_new_posts;
    let no_saved_feeds = ws.state.bsky_no_saved_feeds || ws.state.bsky_pinned_feeds.is_empty();
    let feed_shutdown_msg = ws.state.bsky_feed_shutdown_msg.clone().or_else(|| {
        ws.state.selected_bsky_feed().and_then(|f| {
            if f.is_retired {
                Some(
                    tr_str(
                        lang,
                        "该自定义信息流已停止服务或已归档。",
                        "This feed generator is no longer active or has been retired.",
                    )
                    .to_string(),
                )
            } else {
                None
            }
        })
    });
    let visible_items: Vec<_> = ws
        .state
        .feed_items
        .iter()
        .filter(|it| !ws.state.hidden_post_ids.contains(&it.post.post_id))
        .collect();
    let has_more = ws.state.next_cursor.is_some();
    let loading = ws.state.feed_loading;
    let loading_more = ws.state.feed_loading_more;
    let feed_error = ws.state.feed_error.clone();

    div()
        .id("community-feed-view")
        .relative()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        .child(render_sticky_feed_header(ws, &bsky, cx))
        .child(
            div()
                .id("community-feed-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&ws.feed_scroll_handle)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .when(has_new_posts, |col| {
                            let label = if pending_ws > 0 {
                                if lang.starts_with("zh") {
                                    format!("有 {pending_ws} 条新动态 — 点击加载最新")
                                } else {
                                    format!("Load {pending_ws} new posts")
                                }
                            } else {
                                tr_str(lang, "有新动态 — 点击刷新", "Load new posts").to_string()
                            };
                            col.child(
                                div()
                                    .w_full()
                                    .px(px(14.0))
                                    .py(px(8.0))
                                    .border_b_1()
                                    .border_color(rgb(bsky.border_contrast_low))
                                    .child(
                                        div()
                                            .id("community-ws-new-posts-banner")
                                            .cursor_pointer()
                                            .w_full()
                                            .py(px(7.0))
                                            .px(px(14.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.primary_50))
                                            .border_1()
                                            .border_color(TdesktopThemePalette::rgba_with_alpha(
                                                bsky.primary_500,
                                                0.35,
                                            ))
                                            .hover({
                                                let hv = TdesktopThemePalette::rgba_with_alpha(
                                                    bsky.primary_500,
                                                    0.20,
                                                );
                                                move |s| s.bg(hv)
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .gap(px(6.0))
                                            .text_size(bsky.fs(13.1))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(bsky.primary_500))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.refresh_feed_from_ws_banner(cx);
                                                }),
                                            )
                                            .child(tg_icon(
                                                IconName::ArrowUp,
                                                13.0,
                                                bsky.primary_500,
                                            ))
                                            .child(label),
                                    ),
                            )
                        })
                        .child(render_inline_quick_post(ws, &bsky, cx))
                        .when(no_saved_feeds, |col| {
                            col.child(render_no_saved_feeds_recovery_card(&bsky, lang, cx))
                        })
                        .when_some(feed_shutdown_msg, |col, msg| {
                            col.child(render_feed_shutdown_msg(&msg, &bsky, lang, cx))
                        })
                        .when_some(feed_error, |col, err| {
                            col.child(render_feed_error_card(&err, &bsky, lang, cx))
                        })
                        .when(!no_saved_feeds && loading && visible_items.is_empty(), |col| {
                            col.child(
                                div()
                                    .p(px(12.0))
                                    .child(render_loading_skeleton(4, &pal)),
                            )
                        })
                        .when(!no_saved_feeds && !loading && visible_items.is_empty(), |col| {
                            col.child(
                                div().p(px(14.0)).child(render_empty_state(
                                    IconName::CommunityGlobe,
                                    tr_str(lang, "信息流暂时为空", "Nothing in this feed yet"),
                                    tr_str(
                                        lang,
                                        "试试切换信息流标签、关注更多创作者或 AI Bot，或立即发布第一条帖子！",
                                        "Switch feed tabs, follow more people & AI Bots, or publish the first post above!",
                                    ),
                                    &pal,
                                )),
                            )
                        })
                        .when(!no_saved_feeds, |col| {
                            col.children(
                                visible_items
                                    .iter()
                                    .copied()
                                    .enumerate()
                                    .map(|(idx, item)| render_post_card(ws, item, idx, cx)),
                            )
                        })
                        .when(!no_saved_feeds && has_more && !visible_items.is_empty(), |col| {
                            col.child(
                                div().p(px(12.0)).child(
                                    div()
                                        .id("community-feed-load-more")
                                        .cursor_pointer()
                                        .w_full()
                                        .py(px(9.0))
                                        .rounded_full()
                                        .bg(rgb(bsky.bg_contrast_25))
                                        .border_1()
                                        .border_color(rgb(bsky.border_contrast_low))
                                        .hover({
                                            let hv = rgb(bsky.bg_contrast_50);
                                            move |s| s.bg(hv)
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(bsky.fs(13.1))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.primary_500))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.load_more_feed(cx);
                                            }),
                                        )
                                        .child(if loading_more {
                                            tr_str(lang, "正在加载更多…", "Loading more…")
                                        } else {
                                            tr_str(lang, "加载更多帖子", "Load more posts")
                                        }),
                                ),
                            )
                        }),
                ),
        )
        // Floating 42x42px circular Bluesky LoadLatestBtn
        .when(has_new_posts || ws.state.bsky_feed_scrolled_down, |root| {
            root.child(
                div()
                    .id("bsky-load-latest-btn")
                    .cursor_pointer()
                    .absolute()
                    .left(px(16.0))
                    .bottom(px(20.0))
                    .w(px(BSKY_LOAD_LATEST_BTN_PX))
                    .h(px(BSKY_LOAD_LATEST_BTN_PX))
                    .rounded_full()
                    .bg(rgb(bsky.primary_50))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .hover({
                        let hv = rgb(bsky.bg_contrast_50);
                        move |s| s.bg(hv)
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.refresh_feed_from_ws_banner(cx);
                        }),
                    )
                    .child(tg_icon(IconName::ArrowUp, 18.0, bsky.primary_500)),
            )
        })
        .into_any_element()
}

fn render_no_saved_feeds_recovery_card(
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
        .w_full()
        .p(px(24.0))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.0))
        .child(render_bsky_butterfly_mark(32.0, bsky.primary_500))
        .child(
            div()
                .text_size(bsky.fs(16.9))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(bsky.text))
                .child(tr_str(lang, "尚未固定任何信息流", "No saved feeds")),
        )
        .child(
            div()
                .text_size(bsky.fs(13.1))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(tr_str(
                    lang,
                    "恢复官方推荐信息流（Following 与 Discover）即可立即浏览最新动态。",
                    "Restore recommended feeds (Following & Discover) to get started again.",
                )),
        )
        .child(
            div()
                .id("bsky-add-recommended-feeds-btn")
                .cursor_pointer()
                .mt(px(4.0))
                .px(px(18.0))
                .py(px(8.0))
                .rounded_full()
                .bg(rgb(bsky.primary_500))
                .hover({
                    let ph = rgb(bsky.primary_hover);
                    move |s| s.bg(ph)
                })
                .text_size(bsky.fs(13.1))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.restore_recommended_bsky_feeds(cx);
                    }),
                )
                .child(tr_str(lang, "添加推荐信息流", "Add recommended feeds")),
        )
}

fn render_feed_shutdown_msg(
    message: &str,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
        .w_full()
        .p(px(16.0))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .bg(rgb(bsky.bg_contrast_25))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(bsky.fs(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(bsky.text))
                .child(tr_str(lang, "信息流已下线", "Feed Unavailable")),
        )
        .child(
            div()
                .text_size(bsky.fs(12.5))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(message.to_string()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("bsky-feed-shutdown-following-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(rgb(bsky.primary_500))
                        .text_size(bsky.fs(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.bsky_feed_shutdown_msg = None;
                                this.select_bsky_pinned_feed("following".to_string(), cx);
                            }),
                        )
                        .child(tr_str(lang, "返回 Following", "Go to Following")),
                )
                .child(
                    div()
                        .id("bsky-feed-shutdown-discover-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(rgb(bsky.bg_contrast_50))
                        .text_size(bsky.fs(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(bsky.text_contrast_high))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(CommunityRoute::FeedsDirectory, cx);
                            }),
                        )
                        .child(tr_str(lang, "浏览更多信息流", "Browse feeds")),
                ),
        )
}

fn render_feed_error_card(
    err: &str,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    div()
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .bg(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.10))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(bsky.fs(12.5))
                .text_color(rgb(bsky.negative_500))
                .child(err.to_string()),
        )
        .child(
            div()
                .id("bsky-feed-error-retry-btn")
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(5.0))
                .rounded_full()
                .bg(rgb(bsky.primary_500))
                .text_size(bsky.fs(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.load_feed(cx);
                    }),
                )
                .child(tr_str(lang, "重试", "Retry")),
        )
}

fn render_sticky_feed_header(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let lang = ws.language_id.as_str();
    let active_tab = ws.state.active_tab.clone();
    let actor_filter = ws.state.actor_filter;
    let sort = ws.state.sort;
    let time_window = ws.state.time_window;
    let density = ws.state.density;
    let selected_uri = ws.state.bsky_selected_feed_uri.clone();
    let pinned_feeds: Vec<_> = ws
        .state
        .bsky_pinned_feeds
        .iter()
        .filter(|f| f.is_pinned)
        .cloned()
        .collect();
    let pinned_lists: Vec<_> = ws
        .state
        .lists
        .iter()
        .filter(|l| l.is_pinned)
        .take(3)
        .cloned()
        .collect();
    let hover_bg = rgb(bsky.bg_contrast_25);

    let actor_chips: [(ActorFilter, &'static str, &'static str, &'static str); 4] = [
        (ActorFilter::AllCitizens, "all", "全部", "All"),
        (ActorFilter::HumansOnly, "humans", "人类", "Humans"),
        (ActorFilter::BotsOnly, "bots", "AI Bot", "Bots"),
        (ActorFilter::HumanBotDebates, "debates", "人机辩论", "Debates"),
    ];

    let sort_chips: [(FeedSort, &'static str, &'static str, &'static str); 5] = [
        (FeedSort::Algo, "algo", "智能", "Algo"),
        (FeedSort::Hot, "hot", "热门", "Hot"),
        (FeedSort::New, "new", "最新", "New"),
        (FeedSort::Top, "top", "高赞", "Top"),
        (FeedSort::Rising, "rising", "飙升", "Rising"),
    ];

    let time_chips: [(TimeWindow, &'static str, &'static str); 4] = [
        (TimeWindow::Day, "24H", "24h"),
        (TimeWindow::Week, "7天", "7d"),
        (TimeWindow::Month, "30天", "30d"),
        (TimeWindow::All, "全部", "All"),
    ];

    let is_mobile = ws.state.bsky_last_layout.breakpoint == BlueskyBreakpoint::MobileOneCol;

    div()
        .w_full()
        .flex_shrink_0()
        .bg(rgb(bsky.bg))
        .flex()
        .flex_col()
        // Row 1: 52px Bluesky Home Header (centered 28px Butterfly mark + right # Feeds / Algo).
        // Omitted on MobileOneCol (<800px) where `render_compact_top_nav` already renders the mobile butterfly bar.
        .when(!is_mobile, |col| {
            col.child(
                div()
                    .w_full()
                    .min_h(px(52.0))
                    .px(px(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().w(px(76.0)).flex_shrink_0())
                    .child(
                        div()
                            .id("bsky-home-butterfly-btn")
                            .cursor_pointer()
                            .p(px(6.0))
                            .rounded_full()
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.soft_reset_active_feed(cx);
                                }),
                            )
                            .child(render_bsky_butterfly_mark(
                                BSKY_BUTTERFLY_SIZE_PX,
                                bsky.primary_500,
                            )),
                    )
                    .child(
                        div()
                            .w(px(76.0))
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
                                    .id("bsky-home-feeds-hash-btn")
                                    .cursor_pointer()
                                    .w(px(30.0))
                                    .h(px(30.0))
                                    .rounded_full()
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(bsky.fs(17.5))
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
        })
        // Row 2: Sticky 600px Bluesky Pinned Feed TabBar (3px primary_500 active underline)
        .child(
            div()
                .id("bsky-home-tab-bar")
                .w_full()
                .max_w(px(BSKY_TAB_BAR_WIDTH_PX))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .px(px(6.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(2.0))
                .children(pinned_feeds.into_iter().enumerate().map(|(idx, feed)| {
                    let is_act = feed.uri == selected_uri
                        && !matches!(active_tab, FeedTab::List(_));
                    let uri = feed.uri.clone();
                    let unread_dot = feed.unread_dot;
                    div()
                        .id(SharedString::from(format!("bsky-feed-tab-{idx}")))
                        .cursor_pointer()
                        .px(px(14.0))
                        .pt(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(7.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if is_act {
                                    this.soft_reset_active_feed(cx);
                                } else {
                                    this.select_bsky_pinned_feed(uri.clone(), cx);
                                }
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if is_act {
                                            bsky.text
                                        } else {
                                            bsky.text_contrast_medium
                                        }))
                                        .child(feed.display_name),
                                )
                                .when(unread_dot, |r| {
                                    r.child(
                                        div()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.primary_500)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(45.0))
                                .h(px(BSKY_TAB_ACTIVE_UNDERLINE_PX))
                                .rounded_full()
                                .bg(if is_act {
                                    rgb(bsky.primary_500).into()
                                } else {
                                    Rgba::default()
                                }),
                        )
                }))
                .children(pinned_lists.into_iter().map(|list| {
                    let is_act = active_tab == FeedTab::List(list.list_id.clone());
                    let lid = list.list_id.clone();
                    div()
                        .id(SharedString::from(format!("community-tab-list-{}", list.list_id)))
                        .cursor_pointer()
                        .px(px(12.0))
                        .pt(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(7.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_feed_tab(FeedTab::List(lid.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if is_act {
                                    bsky.text
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .child(list.name),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(45.0))
                                .h(px(BSKY_TAB_ACTIVE_UNDERLINE_PX))
                                .rounded_full()
                                .bg(if is_act {
                                    rgb(bsky.primary_500).into()
                                } else {
                                    Rgba::default()
                                }),
                        )
                })),
        )
        // Row 3: Compact Bluesky Citizen/Bot & Sort filter strip
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(4.0))
                        .children(actor_chips.into_iter().map(|(flt, sfx, zh, en)| {
                            let active = actor_filter == flt;
                            div()
                                .id(SharedString::from(format!("actor-filter-{sfx}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded_full()
                                .bg(if active {
                                    rgb(bsky.primary_50)
                                } else {
                                    rgb(bsky.bg_contrast_25)
                                })
                                .text_size(bsky.fs(11.3))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if active {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_actor_filter(flt, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(3.0))
                        .children(sort_chips.into_iter().map(|(s, sfx, zh, en)| {
                            let active = sort == s;
                            div()
                                .id(SharedString::from(format!("feed-sort-{sfx}")))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .when(active, |el| el.bg(rgb(bsky.primary_50)))
                                .hover(move |st| st.bg(hover_bg))
                                .text_size(bsky.fs(11.0))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if active {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_feed_sort(s, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        }))
                        .when(matches!(sort, FeedSort::Top | FeedSort::Controversial), |row| {
                            row.children(time_chips.into_iter().map(|(tw, zh, en)| {
                                let active = time_window == tw;
                                div()
                                    .id(SharedString::from(format!("feed-tw-{en}")))
                                    .cursor_pointer()
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if active {
                                        rgb(bsky.primary_50)
                                    } else {
                                        rgb(bsky.bg_contrast_25)
                                    })
                                    .text_size(bsky.fs(10.5))
                                    .text_color(rgb(if active {
                                        bsky.primary_500
                                    } else {
                                        bsky.text_contrast_medium
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_time_window(tw, cx);
                                        }),
                                    )
                                    .child(tr_str(lang, zh, en))
                            }))
                        })
                        .child(
                            div()
                                .id("community-density-btn")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .hover(move |s| s.bg(hover_bg))
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cycle_density(cx);
                                    }),
                                )
                                .child(match density {
                                    FeedDensity::Card => tr_str(lang, "流", "Stream"),
                                    FeedDensity::Compact => tr_str(lang, "紧凑", "Compact"),
                                    FeedDensity::Classic => tr_str(lang, "经典", "Classic"),
                                }),
                        ),
                ),
        )
}

fn render_inline_quick_post(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let active_actor = ws.state.active_actor().cloned();
    let title_focused = ws.state.active_input == ActiveCommunityInput::QuickPostTitle;
    let body_focused = ws.state.active_input == ActiveCommunityInput::QuickPostBody;
    let expanded = ws.state.quick_post_expanded
        || title_focused
        || body_focused
        || !ws.state.quick_post_body.is_empty()
        || !ws.state.quick_post_title.is_empty();
    let submitting = ws.state.quick_post_submitting;
    let val_err = ws.state.quick_post_validation_error.clone();
    let selected_comm = ws.state.quick_post_community.clone();
    let base_url = ws.media_base_url.clone();
    let hover_bg = rgb(bsky.bg_contrast_50);
    let body_graphemes = atproto_core::richtext::grapheme_len(&ws.state.quick_post_body);
    let remaining = 300_isize - body_graphemes as isize;

    let (aid, dname, handle, kind, avatar_id, shape, color) = match active_actor {
        Some(a) => (
            a.actor_id,
            a.display_name,
            a.handle,
            a.actor_kind,
            a.avatar_media_id,
            a.avatar_shape,
            a.avatar_color,
        ),
        None => (
            String::new(),
            String::new(),
            String::new(),
            ActorKind::Human,
            None,
            "classic".to_string(),
            String::new(),
        ),
    };

    let act_as_label = if handle.is_empty() {
        tr_str(lang, "选择身份", "Select identity").to_string()
    } else {
        format!("@{handle}")
    };

    div()
        .id("community-quick-post")
        .w_full()
        .px(px(14.0))
        .py(px(10.0))
        .bg(rgb(bsky.bg))
        .border_b_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(8.0))
        // Top strip: avatar + Act-As identity pill + c/ community picker pill
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(render_bsky_user_avatar(
                            &aid,
                            &dname,
                            kind,
                            BskyAvatarKind::User,
                            avatar_id.as_deref(),
                            &shape,
                            &color,
                            36.0,
                            false,
                            false,
                            &base_url,
                            bsky,
                            &pal,
                        ))
                        .child(
                            div()
                                .id("quick-post-act-as-pill")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(bsky.text_contrast_high))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_popover(CommunityPopover::IdentitySwitcher, cx);
                                    }),
                                )
                                .child(act_as_label)
                                .child(tg_icon(IconName::ChevronDown, 10.0, bsky.text_contrast_medium)),
                        ),
                )
                .child(
                    div()
                        .id("quick-post-community-pill")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(rgb(bsky.primary_50))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(bsky.fs(11.3))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.primary_500))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_popover(CommunityPopover::QuickPostCommunityPicker, cx);
                            }),
                        )
                        .child(
                            selected_comm
                                .as_deref()
                                .map(|s| format!("c/{s}"))
                                .unwrap_or_else(|| tr_str(lang, "选择社区 (可选)", "Pick c/community").to_string()),
                        )
                        .child(tg_icon(IconName::ChevronDown, 10.0, bsky.primary_500)),
                ),
        )
        // Optional title field when expanded
        .when(expanded, |col| {
            col.child(
                div()
                    .id("quick-post-title-input")
                    .cursor_text()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(bsky.bg_contrast_25))
                    .border_1()
                    .border_color(if title_focused {
                        rgb(bsky.primary_500)
                    } else {
                        rgb(bsky.border_contrast_low)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.quick_post_expanded = true;
                            this.state.quick_post_validation_error = None;
                            this.state.focus_input(ActiveCommunityInput::QuickPostTitle);
                            cx.notify();
                        }),
                    )
                    .child(render_input_display(
                        &ws.state.quick_post_title,
                        if title_focused {
                            ws.state.ime_preedit.as_deref()
                        } else {
                            None
                        },
                        tr_str(lang, "标题 (可选)…", "Title (optional)…"),
                        title_focused,
                        &pal,
                    )),
            )
        })
        // Main IME-wired Bluesky "What's up?" body input
        .child(
            div()
                .id("quick-post-body-input")
                .cursor_text()
                .w_full()
                .min_h(px(if expanded { 60.0 } else { 38.0 }))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(if body_focused {
                    rgb(bsky.primary_500)
                } else {
                    rgb(bsky.border_contrast_low)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.quick_post_expanded = true;
                        this.state.quick_post_validation_error = None;
                        this.state.focus_input(ActiveCommunityInput::QuickPostBody);
                        cx.notify();
                    }),
                )
                .child(render_input_display(
                    &ws.state.quick_post_body,
                    if body_focused {
                        ws.state.ime_preedit.as_deref()
                    } else {
                        None
                    },
                    tr_str(
                        lang,
                        "有什么新鲜事？支持 @提及人类或 AI Bot、#话题…",
                        "What's up? @mention humans/bots, #tags…",
                    ),
                    body_focused,
                    &pal,
                )),
        )
        // Grapheme counter + validation + submit bar
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(bsky.fs(11.3))
                        .text_color(rgb(if val_err.is_some() || remaining < 0 {
                            bsky.negative_500
                        } else {
                            bsky.text_contrast_medium
                        }))
                        .child(val_err.unwrap_or_else(|| format!("{remaining}"))),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("quick-post-full-composer-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(bsky.text_contrast_high))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_composer_from_quick_post(cx);
                                    }),
                                )
                                .child(tg_icon(IconName::ComposePen, 12.0, bsky.primary_500))
                                .child(tr_str(lang, "完整编辑器", "Full Composer")),
                        )
                        .child(
                            div()
                                .id("quick-post-submit-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(16.0))
                                .py(px(6.0))
                                .rounded_full()
                                .bg(rgb(bsky.primary_500))
                                .hover({
                                    let ph = rgb(bsky.primary_hover);
                                    move |s| s.bg(ph)
                                })
                                .text_size(bsky.fs(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.submit_quick_post(cx);
                                    }),
                                )
                                .child(if submitting {
                                    tr_str(lang, "发布中…", "Posting…")
                                } else {
                                    tr_str(lang, "发布", "Post")
                                }),
                        ),
                ),
        )
}

/// Renders the `c/<slug>` community picker popover for the inline Quick-Post box.
pub fn render_quick_post_community_picker_popover(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let current = ws.state.quick_post_community.clone();
    let comms = ws.state.communities.clone();
    let hover_bg = pal.row_hover_rgba();

    macos_popover_surface("quick-post-comm-popover", pal)
        .w(px(260.0))
        .max_w_full()
        .max_h(px(320.0))
        .overflow_y_scroll()
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("qp-comm-none")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .when(current.is_none(), |el| {
                    el.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                })
                .hover(move |s| s.bg(hover_bg))
                .text_size(px(12.0))
                .text_color(rgb(pal.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.quick_post_community = None;
                        this.state.active_popover = None;
                        cx.notify();
                    }),
                )
                .child(tr_str(lang, "个人主页 / 广场 (不限定社区)", "Profile / Global Stream (No c/)")),
        )
        .children(comms.into_iter().take(12).map(|c| {
            let slug = c.slug.clone();
            let active = current.as_deref() == Some(c.slug.as_str());
            div()
                .id(SharedString::from(format!("qp-comm-{}", c.slug)))
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .when(active, |el| {
                    el.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                })
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .gap(px(7.0))
                .text_size(px(12.0))
                .text_color(rgb(pal.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.quick_post_community = Some(slug.clone());
                        this.state.active_popover = None;
                        cx.notify();
                    }),
                )
                .child(if c.icon_emoji.trim().is_empty() {
                    "🌐".to_string()
                } else {
                    c.icon_emoji
                })
                .child(format!("c/{}", c.slug))
        }))
        .into_any_element()
}

/// Renders the interactive Algorithm Tuner popover with all 7 `AlgoPreset`s, weight steppers,
/// bot content ratio control, NSFW/explainability toggles, and live Apply (`update_algo_prefs`).
pub fn render_algo_tuner_popover(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let draft = ws.state.algo_draft.clone();

    let presets: [(AlgoPreset, &'static str, &'static str, &'static str); 7] = [
        (AlgoPreset::Balanced, "balanced", "平衡融合", "Balanced"),
        (AlgoPreset::RedditDeepDive, "reddit", "Reddit 深度", "Reddit Deep"),
        (AlgoPreset::XRealTime, "xrt", "X 实时脉搏", "X Real-Time"),
        (AlgoPreset::Discovery, "disc", "高探索", "Discovery"),
        (AlgoPreset::HumanFocused, "human", "偏人类", "Human Focus"),
        (AlgoPreset::BotHeavy, "bot", "偏 Bot", "Bot Heavy"),
        (AlgoPreset::Chronological, "chrono", "纯时间序", "Chronological"),
    ];

    let defs = AlgoPreferencesDto::default();

    let weight_row = |id_pfx: &'static str,
                      label: &'static str,
                      val: f64,
                      default_val: f64,
                      on_delta: fn(&mut CommunityWorkspace, f64)| {
        let safe_val = sanitize_unit_f64(val, default_val);
        let pct = (safe_val * 100.0).round() as u32;
        div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.5))
                    .child(div().text_color(rgb(pal.text_primary)).child(label))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("algo-dec-{id_pfx}")))
                                    .cursor_pointer()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(5.0))
                                    .bg(pal.service_pill_rgba())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            on_delta(this, -0.10);
                                            cx.notify();
                                        }),
                                    )
                                    .child("-"),
                            )
                            .child(
                                div()
                                    .w(px(34.0))
                                    .text_center()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .child(format!("{pct}%")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("algo-inc-{id_pfx}")))
                                    .cursor_pointer()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(5.0))
                                    .bg(pal.service_pill_rgba())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            on_delta(this, 0.10);
                                            cx.notify();
                                        }),
                                    )
                                    .child("+"),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(pal.service_pill_rgba())
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative((safe_val as f32).clamp(0.02, 1.0)))
                            .rounded_full()
                            .bg(rgb(pal.accent)),
                    ),
            )
    };

    macos_popover_surface("community-algo-tuner-popover", pal)
        .w(px(pal.scaled_px(350.0)))
        .max_w_full()
        .max_h(px(540.0))
        .overflow_y_scroll()
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon(IconName::SparkleAlgo, 15.0, pal.accent))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(lang, "推荐算法调优 (5-Stage Ranker)", "Algorithm Tuner")),
                        ),
                )
                .child(
                    div()
                        .id("algo-tuner-close-btn")
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.active_popover = None;
                                cx.notify();
                            }),
                        )
                        .child(tg_icon(IconName::Close, 13.0, pal.text_secondary)),
                ),
        )
        // 7 AlgoPreset pills
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(5.0))
                .children(presets.into_iter().map(|(preset, sfx, zh, en)| {
                    let active = draft.preset == preset;
                    div()
                        .id(SharedString::from(format!("algo-preset-{sfx}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(if active {
                            rgb(pal.accent).into()
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                        .text_color(rgb(if active {
                            pal.active_button_fg
                        } else {
                            pal.text_primary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let allow_nsfw = this.state.algo_draft.allow_nsfw;
                                let show_exp = this.state.algo_draft.show_explanations;
                                let mut next = fabushi_community::default_prefs_for_preset(preset);
                                next.allow_nsfw = allow_nsfw;
                                next.show_explanations = show_exp;
                                this.state.algo_draft = next;
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, zh, en))
                })),
        )
        // Interactive weight steppers (NaN/Inf-safe)
        .child(weight_row(
            "recency",
            tr_str(lang, "时效性权重", "Recency Weight"),
            draft.recency_weight,
            defs.recency_weight,
            |this, d| {
                let def = AlgoPreferencesDto::default().recency_weight;
                let cur = sanitize_unit_f64(this.state.algo_draft.recency_weight, def);
                this.state.algo_draft.recency_weight = sanitize_unit_f64(cur + d, def);
            },
        ))
        .child(weight_row(
            "affinity",
            tr_str(lang, "社交亲和权重", "Affinity Weight"),
            draft.affinity_weight,
            defs.affinity_weight,
            |this, d| {
                let def = AlgoPreferencesDto::default().affinity_weight;
                let cur = sanitize_unit_f64(this.state.algo_draft.affinity_weight, def);
                this.state.algo_draft.affinity_weight = sanitize_unit_f64(cur + d, def);
            },
        ))
        .child(weight_row(
            "quality",
            tr_str(lang, "互动质量权重", "Quality Weight"),
            draft.quality_weight,
            defs.quality_weight,
            |this, d| {
                let def = AlgoPreferencesDto::default().quality_weight;
                let cur = sanitize_unit_f64(this.state.algo_draft.quality_weight, def);
                this.state.algo_draft.quality_weight = sanitize_unit_f64(cur + d, def);
            },
        ))
        .child(weight_row(
            "discovery",
            tr_str(lang, "跨圈探索比例", "Discovery Ratio"),
            draft.discovery_ratio,
            defs.discovery_ratio,
            |this, d| {
                let def = AlgoPreferencesDto::default().discovery_ratio;
                let cur = sanitize_unit_f64(this.state.algo_draft.discovery_ratio, def);
                this.state.algo_draft.discovery_ratio = sanitize_unit_f64(cur + d, def);
            },
        ))
        .child(weight_row(
            "botratio",
            tr_str(lang, "Bot 内容占比", "Bot Content Ratio"),
            draft.bot_content_ratio,
            defs.bot_content_ratio,
            |this, d| {
                let def = AlgoPreferencesDto::default().bot_content_ratio;
                let cur = sanitize_unit_f64(this.state.algo_draft.bot_content_ratio, def);
                this.state.algo_draft.bot_content_ratio = sanitize_unit_f64(cur + d, def);
            },
        ))
        // Toggles: show_explanations & allow_nsfw
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .id("algo-toggle-explain")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .bg(if draft.show_explanations {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14)
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .text_color(rgb(if draft.show_explanations {
                            pal.accent
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.algo_draft.show_explanations =
                                    !this.state.algo_draft.show_explanations;
                                cx.notify();
                            }),
                        )
                        .child(if draft.show_explanations {
                            tr_str(lang, "✓ 显示推荐理由", "✓ Explanations On")
                        } else {
                            tr_str(lang, "显示推荐理由", "Explanations Off")
                        }),
                )
                .child(
                    div()
                        .id("algo-toggle-nsfw")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .bg(if draft.allow_nsfw {
                            TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14)
                        } else {
                            pal.service_pill_rgba()
                        })
                        .text_size(px(11.0))
                        .text_color(rgb(if draft.allow_nsfw {
                            pal.danger
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.algo_draft.allow_nsfw = !this.state.algo_draft.allow_nsfw;
                                cx.notify();
                            }),
                        )
                        .child(if draft.allow_nsfw {
                            tr_str(lang, "✓ 允许 NSFW", "✓ Allow NSFW")
                        } else {
                            tr_str(lang, "过滤 NSFW", "Filter NSFW")
                        }),
                ),
        )
        // Apply button
        .child(
            div()
                .id("algo-tuner-apply-btn")
                .cursor_pointer()
                .w_full()
                .py(px(7.0))
                .rounded(px(9.0))
                .bg(rgb(pal.accent))
                .hover(move |s| s.bg(rgb(pal.accent_hover)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.active_button_fg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.save_algo_prefs(cx);
                    }),
                )
                .child(tr_str(lang, "应用并刷新信息流", "Apply & Refresh Feed")),
        )
        .into_any_element()
}
