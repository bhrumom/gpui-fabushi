//! X/Twitter-style unified Moments ("动态") timeline & Bot Home Page renderer.
//!
//! Displays posts authored by Human users (self & others), AI Bots (manual, user-requested,
//! and autonomous experience summaries), and curated briefings in a clean minimalist X/Twitter
//! single-column layout with:
//! - Pinned sticky top bar (`46px`, `border_b_1`)
//! - Per-Bot X/Twitter Profile Header (3:1 cover + left circular overlapping avatar + stats + underline tabs)
//! - Global X timeline with sleek `切换身份 ▾` switcher & inline `"有什么新鲜事？"` composer
//! - Taffy 0.9.0-safe `.grid().grid_cols(1)` + `.overflow_x_hidden()` scroll column
//! - Circular avatars, single-line X author header (`Name + BOT + @handle · rel_time`),
//!   rounded 1–9 photo mosaic, X 4-icon action bar (`💬` Reply / `↻` Repost / `♡` Like / `🔖` Bookmark),
//!   and inline X threaded replies with CJK IME support.

use std::ops::Range;

use fabushi_harness::feed::{
    FeedActionKind, FeedAttachmentCard, FeedAuthorKind, FeedMomentMedia, FeedPost, FeedPostOrigin,
    FeedSignalKind, MomentFeedbackKind, MomentRankMode,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::components::ui::{notify_caret_activity, render_unified_single_line_input};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed::{
    cached_parse_editorial_body_links, format_compact_tweet_count, format_editorial_relative_time,
    render_editorial_preview_cards,
};
use super::editorial_feed_cards::render_editorial_attachment_cards;
use super::editorial_feed_controls::{
    EditorialActionKind, EditorialFeedDisplayMode, EditorialFeedFilter, EditorialPreviewCard,
    EditorialSourceLink, editorial_ime_anchor, render_editorial_controls_panel,
    render_editorial_status_banner, render_provider_unavailable_banner,
};
use super::moments_album::render_moments_profile_album;
use super::moments_books_tab::render_moments_books_tab;
use super::moments_composer::render_moments_composer;
use super::moments_games_tab::render_moments_games_tab;
use super::moments_header::{
    XUnderlineTabItem, render_moment_actor_avatar, render_moments_butler_status_bar,
    render_moments_reco_profile_panel, render_x_identity_switcher_if_open, render_x_profile_header,
    render_x_sticky_top_bar, render_x_underline_tabs_bar, resolve_moment_image_source,
};
use super::moments_music_tab::render_moments_music_tab;
use super::moments_scenes_tab::render_moments_scenes_tab;
use super::moments_shop_tab::render_moments_shop_tab;
use super::moments_state::{
    MomentsButlerStatusSummary, MomentsEntryContext, MomentsFeedTab, MomentsSubView,
    butler_archetype_badge_label, clean_moment_handle, effective_post_author_id,
    infer_butler_archetype_from_post, is_actor_post,
};
use super::shared_widgets::resolve_community_media_url;
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

const LONG_BODY_CHAR_LIMIT: usize = 420;
const LONG_BODY_LINE_LIMIT: usize = 11;
const VISIBLE_REPLIES_COLLAPSED_CAP: usize = 4;

/// Root renderer for the unified X/Twitter-style `动态` surface (Standalone & DockedSidebar).
pub fn render_moments_surface(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let ed = &ws.state.editorial;
    let now_ms = chrono::Utc::now().timestamp_millis();

    let scroll_body: AnyElement = match &moments.sub_view {
        MomentsSubView::ProfileAlbum { actor_id } => {
            render_moments_profile_album(ws, actor_id, mode, cx)
        }
        MomentsSubView::Feed => {
            let active_identity = moments.active_identity(is_zh);
            let active_aid = active_identity.actor_id.clone();
            let is_bot_context = matches!(moments.entry_context, MomentsEntryContext::Bot { .. });
            let active_feed_tab = moments.feed_tab;

            let all_tab_label = if docked {
                tr_str(lang, "全部", "All").to_string()
            } else {
                tr_str(lang, "全部动态", "For You").to_string()
            };
            let actor_posts_tab_label = if is_bot_context || active_identity.is_bot() {
                if docked {
                    tr_str(lang, "TA的", "Bot").to_string()
                } else {
                    tr_str(lang, "TA 的动态", "Bot Posts").to_string()
                }
            } else if docked {
                tr_str(lang, "我的", "Mine").to_string()
            } else {
                tr_str(lang, "我的动态", "My Posts").to_string()
            };

            let feed_tabs = vec![
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-all"),
                    label: all_tab_label,
                    active: active_feed_tab == MomentsFeedTab::All,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::All, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-media"),
                    label: tr_str(lang, "图文", "Media").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Media,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Media, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-code-scenes"),
                    label: tr_str(lang, "代码场景", "Scenes").to_string(),
                    active: active_feed_tab == MomentsFeedTab::CodeScenes,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::CodeScenes, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-music"),
                    label: tr_str(lang, "音乐", "Music").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Music,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Music, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-books"),
                    label: tr_str(lang, "图书", "Books").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Books,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Books, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-games"),
                    label: tr_str(lang, "游戏", "Games").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Games,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Games, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-shop"),
                    label: tr_str(lang, "商品", "Shop").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Shop,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Shop, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-actor"),
                    label: actor_posts_tab_label,
                    active: active_feed_tab == MomentsFeedTab::ActorPosts,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::ActorPosts, cx);
                    }),
                },
                XUnderlineTabItem {
                    id: SharedString::from("moments-x-feed-tab-liked"),
                    label: tr_str(lang, "赞过", "Likes").to_string(),
                    active: active_feed_tab == MomentsFeedTab::Liked,
                    on_select: Box::new(|this, cx| {
                        this.set_moment_feed_tab(MomentsFeedTab::Liked, cx);
                    }),
                },
            ];

            let mut feed_col = div().w_full().min_w(px(0.0)).flex().flex_col();

            // Global mode: Identity switcher card drops cleanly right below sticky top bar
            if let Some(switcher) = render_x_identity_switcher_if_open(ws, mode, cx) {
                feed_col = feed_col.child(switcher);
            }

            // Per-Bot docked `动态` tab opens directly with that Bot's X/Twitter Profile Header
            if is_bot_context {
                feed_col = feed_col.child(render_x_profile_header(
                    ws,
                    &active_identity,
                    mode,
                    false,
                    cx,
                ));
            }

            // Underline Tabs Bar (WeChat Channels clean scrollable strip)
            feed_col = feed_col.child(render_x_underline_tabs_bar(feed_tabs, docked, &pal, cx));

            // Dedicated vertical tabs (`代码场景` / `音乐` / `图书` / `游戏` / `商品`) hide the post composer
            // and render their clean showcase directly below the underline tabs bar.
            if active_feed_tab.is_vertical_tab() {
                let vertical_body = match active_feed_tab {
                    MomentsFeedTab::CodeScenes => render_moments_scenes_tab(ws, mode, cx),
                    MomentsFeedTab::Music => render_moments_music_tab(ws, mode, cx),
                    MomentsFeedTab::Books => render_moments_books_tab(ws, mode, cx),
                    MomentsFeedTab::Games => render_moments_games_tab(ws, mode, cx),
                    MomentsFeedTab::Shop => render_moments_shop_tab(ws, mode, cx),
                    _ => div().into_any_element(),
                };
                feed_col = feed_col.child(vertical_body);
            } else {
                let visible_posts: Vec<&FeedPost> = moments
                    .posts
                    .iter()
                    .filter(|p| {
                        if p.dismissed {
                            return false;
                        }
                        let matches_feed_tab = match active_feed_tab {
                            MomentsFeedTab::All => true,
                            MomentsFeedTab::ActorPosts => is_actor_post(p, &active_aid),
                            MomentsFeedTab::Media => !p.media.is_empty(),
                            MomentsFeedTab::Liked => moments.is_post_liked_by(p, &active_aid),
                            MomentsFeedTab::CodeScenes
                            | MomentsFeedTab::Music
                            | MomentsFeedTab::Books
                            | MomentsFeedTab::Games
                            | MomentsFeedTab::Shop => false,
                        };
                        if !matches_feed_tab {
                            return false;
                        }
                        match ed.filter {
                            EditorialFeedFilter::All => true,
                            EditorialFeedFilter::Unread => !p.is_read,
                            EditorialFeedFilter::Actionable => {
                                p.action_kind == FeedActionKind::StartNow
                                    || matches!(
                                        p.signal_kind,
                                        FeedSignalKind::ActionRequired
                                            | FeedSignalKind::WorkflowAlert
                                            | FeedSignalKind::ConnectorHealth
                                    )
                                    || p.action_prompt.is_some()
                            }
                            EditorialFeedFilter::Deadlines => {
                                p.deadline_at_ms.is_some()
                                    || p.signal_kind == FeedSignalKind::Deadline
                                    || p.attachment_cards
                                        .iter()
                                        .any(|c| matches!(c, FeedAttachmentCard::Deadline { .. }))
                            }
                            EditorialFeedFilter::Liked => moments.is_post_liked_by(p, &active_aid),
                            EditorialFeedFilter::Bookmarked => p.is_bookmarked,
                        }
                    })
                    .collect();

                // Living Butler live agenda/budget status strip + 1-click Organize button
                feed_col = feed_col.child(render_moments_butler_status_bar(ws, mode, cx));

                // Inline X "有什么新鲜事？" Composer for post-stream tabs
                feed_col = feed_col.child(render_moments_composer(ws, mode, true, cx));

                if moments.reco_profile_open {
                    feed_col = feed_col.child(render_moments_reco_profile_panel(ws, mode, cx));
                }

                // Collapsible Editorial Brief / Controls / Status / Sync Error banners
                let banner_pad = if docked { 12.0 } else { 16.0 };
                if ed.controls_open {
                    feed_col = feed_col.child(
                        div()
                            .w_full()
                            .px(px(banner_pad))
                            .pt(px(10.0))
                            .child(render_editorial_controls_panel(ws, mode, cx)),
                    );
                } else if let Some(ref reason) = ed.provider_unavailable_reason {
                    feed_col = feed_col.child(
                        div()
                            .w_full()
                            .px(px(banner_pad))
                            .pt(px(10.0))
                            .child(render_provider_unavailable_banner(reason, &pal, lang, cx)),
                    );
                } else if let Some((ref notice, is_err)) = ed.status_notice {
                    feed_col = feed_col.child(
                        div()
                            .w_full()
                            .px(px(banner_pad))
                            .pt(px(10.0))
                            .child(render_editorial_status_banner(
                                notice,
                                is_err,
                                ed.is_generating,
                                &pal,
                                lang,
                                cx,
                            )),
                    );
                }

                if let Some(ref sync_err) = moments.sync_error {
                    feed_col = feed_col.child(
                        div().w_full().px(px(banner_pad)).pt(px(8.0)).child(
                            div()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(sync_err.clone()),
                                )
                                .child(
                                    div()
                                        .id("moments-sync-err-dismiss")
                                        .cursor_pointer()
                                        .px(px(5.0))
                                        .text_size(px(12.0))
                                        .text_color(ob.text_dim())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.state.moments.sync_error = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child("×"),
                                ),
                        ),
                    );
                }

                if ed.is_generating {
                    feed_col = feed_col.child(
                        div()
                            .w_full()
                            .px(px(banner_pad))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                12.5,
                                ob.accent_text(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_secondary())
                                    .child(tr_str(
                                        lang,
                                        "正在为你生成新动态…",
                                        "Generating fresh feed insight…",
                                    )),
                            ),
                    );
                }

                if ed.filter != EditorialFeedFilter::All {
                    feed_col = feed_col.child(
                        div()
                            .w_full()
                            .px(px(banner_pad))
                            .py(px(7.0))
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "当前筛选", "Filter"),
                                        ed.filter.label(lang)
                                    )),
                            )
                            .child(
                                div()
                                    .id("moments-clear-filter-btn")
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.accent_text())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_editorial_filter(EditorialFeedFilter::All, cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "显示全部", "Show All")),
                            ),
                    );
                }

                // Unified X Post Stream or honest empty state
                if visible_posts.is_empty() {
                    let filtered_out = moments.posts.iter().any(|p| !p.dismissed)
                        && (ed.filter != EditorialFeedFilter::All
                            || active_feed_tab != MomentsFeedTab::All);
                    feed_col = feed_col.child(render_moments_empty_state(
                        filtered_out,
                        active_feed_tab,
                        active_identity.is_bot(),
                        &moments.butler_status,
                        ed.is_generating,
                        &pal,
                        lang,
                        cx,
                    ));
                } else {
                    let mut stream = div().w_full().min_w(px(0.0)).flex().flex_col();
                    for (idx, post) in visible_posts.iter().copied().enumerate() {
                        stream = stream.child(render_moment_feed_card(
                            ws, post, idx, mode, now_ms, is_zh, "feed", cx,
                        ));
                    }
                    feed_col = feed_col.child(stream);
                }
            }

            feed_col.into_any_element()
        }
    };

    // Use a 1-column CSS Grid (`repeat(1, minmax(0, 1fr))`) inside `overflow_y_scroll().overflow_x_hidden()`
    // matching `editorial_feed.rs` so Taffy 0.9.0 always resolves a definite track width and never
    // clips wrapped post prose off the right viewport edge at narrow docked widths (`380-460px`).
    let scroll_grid = div()
        .id(if docked {
            "moments-column-docked"
        } else {
            "moments-column-standalone"
        })
        .w_full()
        .min_w(px(0.0))
        .pb(px(56.0))
        .grid()
        .grid_cols(1)
        .child(scroll_body);

    let scroll_area = div()
        .id(if docked {
            "moments-scroll-docked"
        } else {
            "moments-scroll-standalone"
        })
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_y_scroll()
        .overflow_x_hidden()
        .when(!docked, |el| el.track_scroll(&ws.feed_scroll_handle))
        .child(scroll_grid);

    let x_timeline_frame = div()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .when(!docked, |el| {
            el.max_w(px(620.0))
                .mx_auto()
                .border_l_1()
                .border_r_1()
                .border_color(ob.border_hairline())
        })
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(render_x_sticky_top_bar(ws, mode, cx))
        .child(scroll_area);

    div()
        .id(if docked {
            "moments-root-docked"
        } else {
            "moments-root-standalone"
        })
        .relative()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .h_full()
        .bg(ob.bg_canvas())
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                let mut changed = this.state.moments.close_transient_popovers();
                if this.state.editorial.open_menu_post_id.take().is_some() {
                    changed = true;
                }
                if this.has_active_editorial_input() {
                    this.state.blur_input();
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            }),
        )
        .child(x_timeline_frame)
        .into_any_element()
}

/// Renders a single minimalist X/Twitter-style post card (reused in both the unified timeline
/// and every actor's X/Twitter Profile Home Page).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moment_feed_card(
    ws: &CommunityWorkspace,
    post: &FeedPost,
    idx: usize,
    mode: EditorialFeedDisplayMode,
    now_ms: i64,
    is_zh: bool,
    id_prefix: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let lang = ws.language_id.as_str();
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let active_identity = moments.active_identity(is_zh);
    let side_pad = if docked { 12.0 } else { 16.0 };
    let avatar_sz = if docked { 34.0 } else { 40.0 };

    let author_id = effective_post_author_id(post);
    let resolved_author = moments.resolve_actor(&author_id, is_zh);
    let author_name = if !post.author_name.trim().is_empty() {
        post.author_name.clone()
    } else {
        resolved_author.display_name.clone()
    };
    let author_handle = post
        .author_handle
        .as_deref()
        .and_then(clean_moment_handle)
        .map(|h| format!("@{h}"))
        .unwrap_or_else(|| resolved_author.display_handle());
    let avatar_seed = if !resolved_author.avatar_seed.trim().is_empty() {
        resolved_author.avatar_seed.clone()
    } else {
        author_id.clone()
    };
    let avatar_shape = resolved_author
        .avatar_shape
        .as_deref()
        .or(post.author_avatar_shape.as_deref());
    let avatar_color = resolved_author
        .avatar_color
        .as_deref()
        .or(post.author_avatar_color.as_deref());
    let avatar_url = resolved_author
        .avatar_url
        .as_deref()
        .or(post.author_avatar_url.as_deref());

    let effective_kind = if post.author_kind == FeedAuthorKind::SystemEditorial
        && (post.author_bot_id.is_some_and(|id| id > 0)
            || resolved_author.actor_kind == FeedAuthorKind::Bot)
    {
        FeedAuthorKind::Bot
    } else {
        post.author_kind
    };
    let author_avatar = render_moment_actor_avatar(
        &author_id,
        effective_kind,
        &author_name,
        &avatar_seed,
        avatar_shape,
        avatar_color,
        avatar_url,
        &ws.media_base_url,
        avatar_sz,
        &pal,
    );

    let is_menu_open = moments.action_popover_post_id.as_deref() == Some(post.id.as_str());
    let is_commenting = moments.commenting_post_id.as_deref() == Some(post.id.as_str());
    let is_liked = moments.is_post_liked_by(post, &active_identity.actor_id);
    let can_delete = moments.can_delete_post(post);
    let rel_time = format_editorial_relative_time(post.created_at_ms, now_ms, is_zh);

    // Butler archetype badge (`进展里程碑` / `顺手留意` / `离线笔记` / `轻量提案` / `需要介入`)
    // takes priority over generic origin badges when present.
    let butler_archetype = infer_butler_archetype_from_post(post);
    let butler_archetype_pill: Option<(&str, Rgba, Rgba)> = butler_archetype
        .as_deref()
        .and_then(|arch| {
            let label = butler_archetype_badge_label(arch, lang)?;
            let (bg, fg) = match arch {
                "milestone_artifact" => (
                    TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.16),
                    rgb(0x10B981),
                ),
                "sleep_reflection" => (
                    TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.15),
                    rgb(0x8B5CF6),
                ),
                "soft_proposal" => (
                    TdesktopThemePalette::rgba_with_alpha(0x0EA5E9, 0.15),
                    rgb(0x0284C7),
                ),
                "intervention_notice" => (
                    TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.18),
                    rgb(0xD97706),
                ),
                _ => (ob.accent_soft(), ob.accent_text()),
            };
            Some((label, bg, fg))
        });

    // Subtle origin badge matching `editorial_feed.rs` X-style cards (shown when no butler archetype pill)
    let origin_badge: Option<(&str, bool)> = if butler_archetype_pill.is_some() {
        None
    } else {
        match (post.moment_origin, effective_kind) {
            (FeedPostOrigin::BotAutonomous, _) => {
                Some((tr_str(lang, "自主总结", "Auto Insight"), true))
            }
            (_, FeedAuthorKind::Bot) => Some(("BOT", true)),
            (FeedPostOrigin::EditorialCurated, FeedAuthorKind::SystemEditorial) => {
                Some((tr_str(lang, "精选", "Briefing"), false))
            }
            _ => None,
        }
    };

    // Body prose with clickable inline links + long-text "显示更多/收起"
    let body_expanded = moments.expanded_body_post_ids.contains(&post.id);
    let needs_collapse = post.body.chars().count() > LONG_BODY_CHAR_LIMIT
        || post.body.lines().count() > LONG_BODY_LINE_LIMIT;
    let display_body: String = if needs_collapse && !body_expanded {
        let mut s: String = post.body.chars().take(LONG_BODY_CHAR_LIMIT).collect();
        s.push('…');
        s
    } else {
        post.body.clone()
    };

    let ed_links: Vec<EditorialSourceLink> = post
        .source_links
        .iter()
        .map(|l| EditorialSourceLink {
            label: l.label.clone(),
            url: l.url.clone(),
            domain: l.domain.clone(),
        })
        .collect();
    let parsed = cached_parse_editorial_body_links(&post.id, &display_body, &ed_links);

    let body_el: AnyElement = if parsed.inline_links.is_empty() {
        div()
            .w_full()
            .min_w(px(0.0))
            .whitespace_normal()
            .overflow_hidden()
            .text_size(px(if docked { 13.5 } else { 14.5 }))
            .line_height(px(if docked { 20.5 } else { 22.0 }))
            .text_color(ob.text_primary())
            .child(parsed.plain_text.clone())
            .into_any_element()
    } else {
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> =
            Vec::with_capacity(parsed.inline_links.len());
        let mut ranges: Vec<Range<usize>> = Vec::with_capacity(parsed.inline_links.len());
        let mut urls: Vec<String> = Vec::with_capacity(parsed.inline_links.len());
        for (range, url) in &parsed.inline_links {
            let mut hs = HighlightStyle::default();
            hs.color = Some(Hsla::from(ob.accent_text()));
            highlights.push((range.clone(), hs));
            ranges.push(range.clone());
            urls.push(url.clone());
        }
        let styled = StyledText::new(SharedString::from(parsed.plain_text.clone()))
            .with_highlights(highlights);
        let weak = cx.weak_entity();
        let pid_read = post.id.clone();
        let interactive = InteractiveText::new(
            SharedString::from(format!("moment-body-{id_prefix}-{}-{idx}", post.id)),
            styled,
        )
        .on_click(ranges, move |range_ix, _, app_cx| {
            if let Some(url) = urls.get(range_ix).cloned() {
                let pid = pid_read.clone();
                let _ = weak.update(app_cx, |this, view_cx| {
                    this.record_moment_click_and_mark_read(pid, view_cx);
                    this.open_editorial_link(url, view_cx);
                });
            }
        });
        div()
            .w_full()
            .min_w(px(0.0))
            .whitespace_normal()
            .overflow_hidden()
            .text_size(px(if docked { 13.5 } else { 14.5 }))
            .line_height(px(if docked { 20.5 } else { 22.0 }))
            .text_color(ob.text_primary())
            .child(interactive)
            .into_any_element()
    };

    let trimmed_title = post.title.trim();
    let show_title = !trimmed_title.is_empty() && !post.body.trim().starts_with(trimmed_title);

    let author_id_avatar = author_id.clone();
    let author_id_name = author_id.clone();
    let author_id_menu = author_id.clone();
    let post_id_toggle_body = post.id.clone();
    let post_id_menu = post.id.clone();
    let post_id_reply = post.id.clone();
    let post_id_repost = post.id.clone();
    let post_id_like = post.id.clone();
    let post_id_bookmark = post.id.clone();
    let post_id_share = post.id.clone();
    let post_id_del_menu = post.id.clone();
    let post_id_discuss_menu = post.id.clone();
    let post_id_start_menu = post.id.clone();
    let post_id_start_bar = post.id.clone();
    let post_id_butler_discuss = post.id.clone();
    let post_id_butler_act = post.id.clone();
    let post_id_butler_less = post.id.clone();
    let author_id_mute = author_id.clone();
    let post_id_not_interested = post.id.clone();
    let post_id_hide_menu = post.id.clone();
    let post_id_mute_topic = post.id.clone();
    let post_id_mute_author = post.id.clone();
    let primary_tag_for_mute = post
        .tags
        .first()
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty());
    let is_bot_autonomous = post.moment_origin == FeedPostOrigin::BotAutonomous;
    let is_bot_or_butler_card = effective_kind != FeedAuthorKind::Human
        || post.moment_origin != FeedPostOrigin::Manual
        || butler_archetype.is_some();
    let is_start_now =
        post.action_kind == FeedActionKind::StartNow || post.action_prompt.is_some();
    let reco_reason_text = if moments.rank_mode == MomentRankMode::Recommended {
        moments
            .recommendation_reasons
            .get(&post.id)
            .cloned()
            .or_else(|| {
                let w = post.why_shown.trim();
                (!w.is_empty() && !w.starts_with("butler:")).then(|| w.to_string())
            })
    } else {
        None
    };

    // 1. Single-line X Author Header: Bold Name + Archetype/BOT badge + @handle + · rel_time | unread dot + ···
    let author_header = div()
        .w_full()
        .min_w(px(0.0))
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
                .gap(px(5.0))
                .overflow_hidden()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-author-name-{id_prefix}-{idx}"
                        )))
                        .flex_shrink_0()
                        .max_w(px(if docked { 132.0 } else { 210.0 }))
                        .truncate()
                        .cursor_pointer()
                        .text_size(px(if docked { 13.5 } else { 14.5 }))
                        .line_height(px(19.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .hover(|s| s.opacity(0.80))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_moment_profile_album(author_id_name.clone(), cx);
                            }),
                        )
                        .child(author_name),
                )
                .when_some(butler_archetype_pill, |row, (label, bg, fg)| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(bg)
                            .text_size(px(9.5))
                            .line_height(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(label),
                    )
                })
                .when_some(origin_badge, |row, (label, is_bot_tone)| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if is_bot_tone {
                                ob.accent_soft()
                            } else {
                                ob.bg_control()
                            })
                            .text_size(px(9.5))
                            .line_height(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_bot_tone {
                                ob.accent_text()
                            } else {
                                ob.text_muted()
                            })
                            .child(label),
                    )
                })
                .child(
                    div()
                        .flex_shrink()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(ob.text_muted())
                        .child(author_handle),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(ob.text_dim())
                        .child(format!("· {rel_time}")),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(4.0))
                .when(!post.is_read, |row| {
                    row.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(ob.accent()))
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-more-btn-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_full()
                        .bg(if is_menu_open {
                            ob.bg_control_hover()
                        } else {
                            Rgba::default()
                        })
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_moment_post_action_popover(post_id_menu.clone(), cx);
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::MoreHorizontal,
                            14.5,
                            ob.text_muted(),
                        )),
                ),
        );

    let mut right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(author_header);

    if let Some(reason_label) = reco_reason_text {
        let prefix = tr_str(lang, "推荐", "For You");
        right_col = right_col.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(ob.text_dim())
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Sparkles,
                    10.5,
                    ob.text_dim(),
                ))
                .child(div().truncate().child(format!("{prefix} · {reason_label}"))),
        );
    }

    // Subtle inline X overflow menu when `···` is toggled (View Profile / Discuss / Start / Feedback / Delete)
    if is_menu_open {
        right_col = right_col.child(
            div()
                .id(SharedString::from(format!(
                    "moment-x-menu-{id_prefix}-{idx}"
                )))
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-menu-profile-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_moment_profile_album(author_id_menu.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "查看主页", "View profile")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-menu-discuss-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.moments.action_popover_post_id = None;
                                this.discuss_editorial_post(post_id_discuss_menu.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "在聊天中讨论", "Discuss in chat")),
                )
                .when(is_start_now, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-menu-start-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(ob.accent_soft())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.accent_text())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.moments.action_popover_post_id = None;
                                    this.start_editorial_post_action(
                                        post_id_start_menu.clone(),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "✨ 立即开始", "✨ Start now")),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-menu-not-interested-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_moment_feedback(
                                    post_id_not_interested.clone(),
                                    MomentFeedbackKind::NotInterested,
                                    None,
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "不感兴趣", "Not Interested")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-menu-hide-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_moment_feedback(
                                    post_id_hide_menu.clone(),
                                    MomentFeedbackKind::Hide,
                                    None,
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "隐藏此动态", "Hide Post")),
                )
                .when_some(primary_tag_for_mute, |row, tag_to_mute| {
                    let tag_label = if is_zh {
                        format!("少看「#{tag_to_mute}」")
                    } else {
                        format!("Mute #{tag_to_mute}")
                    };
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-menu-mute-topic-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_moment_feedback(
                                        post_id_mute_topic.clone(),
                                        MomentFeedbackKind::MuteTopic {
                                            topic: tag_to_mute.clone(),
                                        },
                                        None,
                                        cx,
                                    );
                                }),
                            )
                            .child(tag_label),
                    )
                })
                .when(is_bot_autonomous, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-menu-mute-author-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_moment_feedback(
                                        post_id_mute_author.clone(),
                                        MomentFeedbackKind::MuteAuthor {
                                            author_id: author_id_mute.clone(),
                                        },
                                        None,
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(
                                lang,
                                "屏蔽该作者自动总结",
                                "Mute Bot Auto Insights",
                            )),
                    )
                })
                .when(!can_delete, |row| {
                    let post_id_rep = post.id.clone();
                    let title_rep: String = if !post.title.trim().is_empty() {
                        post.title.trim().chars().take(60).collect()
                    } else {
                        post.body.trim().chars().take(60).collect()
                    };
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-menu-report-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.danger())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.moments.action_popover_post_id = None;
                                    this.emit_action(
                                        super::state::CommunityWorkspaceAction::OpenContentReportModal {
                                            domain: fabushi_proto::moderation_contracts::ModerationContentDomain::Moment,
                                            target_id: post_id_rep.clone(),
                                            target_title: title_rep.clone(),
                                        },
                                        cx,
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "举报", "Report")),
                    )
                })
                .when(can_delete, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-menu-delete-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.danger())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_moment_post(post_id_del_menu.clone(), cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Trash,
                                12.0,
                                ob.danger(),
                            ))
                            .child(tr_str(lang, "删除", "Delete")),
                    )
                }),
        );
    }

    if show_title {
        right_col = right_col.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .whitespace_normal()
                .overflow_hidden()
                .text_size(px(if docked { 14.0 } else { 15.0 }))
                .line_height(px(21.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(trimmed_title.to_string()),
        );
    }

    right_col = right_col.child(body_el);

    if needs_collapse {
        right_col = right_col.child(
            div()
                .id(SharedString::from(format!(
                    "moment-expand-body-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.accent_text())
                .hover(|s| s.opacity(0.82))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_moment_body_expanded(post_id_toggle_body.clone(), cx);
                    }),
                )
                .child(if body_expanded {
                    tr_str(lang, "收起", "Show less")
                } else {
                    tr_str(lang, "显示更多", "Show more")
                }),
        );
    }

    // Blue X-style #hashtags row
    if !post.tags.is_empty() {
        let mut tags_row = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for tag in &post.tags {
            tags_row = tags_row.child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.accent_text())
                    .child(format!("#{tag}")),
            );
        }
        right_col = right_col.child(tags_row);
    }

    // X-style Rounded 1–9 Photo Mosaic
    if !post.media.is_empty() {
        right_col = right_col.child(render_x_media_mosaic(
            &post.id,
            idx,
            id_prefix,
            &post.media,
            docked,
            &ws.media_base_url,
            &pal,
            cx,
        ));
    }

    // Feed v2 Structured Attachment Cards (Deadline, Status, Checklist)
    if !post.attachment_cards.is_empty() {
        let fallback_action = match post.action_kind {
            FeedActionKind::StartNow => EditorialActionKind::StartNow,
            FeedActionKind::Discuss => EditorialActionKind::Discuss,
        };
        right_col = right_col.child(render_editorial_attachment_cards(
            &post.id,
            &post.attachment_cards,
            fallback_action,
            idx,
            docked,
            now_ms,
            is_zh,
            &pal,
            lang,
            cx,
        ));
    }

    // External URL Preview Cards
    if !post.preview_cards.is_empty() {
        let ed_cards: Vec<EditorialPreviewCard> = post
            .preview_cards
            .iter()
            .map(|c| EditorialPreviewCard {
                site_name: c.site_name.clone(),
                tag: None,
                title: c.title.clone(),
                excerpt: c.excerpt.clone(),
                domain: c.domain.clone(),
                url: c.url.clone(),
                image_url: c.image_url.clone(),
            })
            .collect();
        right_col = right_col.child(render_editorial_preview_cards(
            &post.id, &ed_cards, idx, docked, &pal, cx,
        ));
    }

    // 2. X/Twitter 4-Icon Action Bar (Reply / Repost / Like / Bookmark + Share & optional Start CTA)
    let reply_count_txt = format_compact_tweet_count(post.comments.len() as u32);
    let repost_count_txt = format_compact_tweet_count(post.repost_count);
    let effective_likes = post.likes.len().max(post.like_count as usize) as u32;
    let like_count_txt = format_compact_tweet_count(effective_likes);

    let reply_color: Rgba = if is_commenting {
        ob.accent_text()
    } else {
        ob.text_muted()
    };
    let repost_color: Rgba = if post.is_reposted {
        if is_dark {
            rgb(0x00BA7C)
        } else {
            rgb(0x008A5E)
        }
    } else {
        ob.text_muted()
    };
    let heart_color: Rgba = if is_liked {
        if is_dark {
            rgb(0xF91880)
        } else {
            rgb(0xE0245E)
        }
    } else {
        ob.text_muted()
    };
    let bookmark_color: Rgba = if post.is_bookmarked {
        ob.accent_text()
    } else {
        ob.text_muted()
    };

    let action_bar = div()
        .w_full()
        .min_w(px(0.0))
        .max_w(px(460.0))
        .pt(px(4.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        // 1. Reply (`💬` + count, toggles inline X reply composer)
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-x-reply-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .px(px(7.0))
                .py(px(4.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .gap(px(4.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.state.moments.commenting_post_id.as_deref()
                            == Some(post_id_reply.as_str())
                            && this.state.moments.comment_reply_to_id.is_none()
                        {
                            this.cancel_moment_comment(cx);
                        } else {
                            this.begin_moment_comment(post_id_reply.clone(), None, None, cx);
                        }
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::MessageCircle,
                    14.5,
                    reply_color,
                ))
                .when_some(reply_count_txt, |btn, cnt| {
                    btn.child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .text_color(reply_color)
                            .child(cnt),
                    )
                }),
        )
        // 2. Repost (`↻` + count, emerald when active)
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-x-repost-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .px(px(7.0))
                .py(px(4.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .gap(px(4.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_editorial_post_repost(post_id_repost.clone(), cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::Repost, 14.5, repost_color))
                .when_some(repost_count_txt, |btn, cnt| {
                    btn.child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .text_color(repost_color)
                            .child(cnt),
                    )
                }),
        )
        // 3. Like (`♡`/`♥` + count, X pink when active, server-synced multi-actor likes)
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-x-like-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .px(px(7.0))
                .py(px(4.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .gap(px(4.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_moment_like(post_id_like.clone(), cx);
                    }),
                )
                .child(openbot_stage_icon(
                    if is_liked {
                        OpenBotStageIcon::HeartFilled
                    } else {
                        OpenBotStageIcon::Heart
                    },
                    14.5,
                    heart_color,
                ))
                .when_some(like_count_txt, |btn, cnt| {
                    btn.child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .text_color(heart_color)
                            .child(cnt),
                    )
                }),
        )
        // 4. Bookmark (`🔖`, accent when saved)
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-x-bookmark-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .px(px(7.0))
                .py(px(4.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_editorial_post_bookmark(post_id_bookmark.clone(), cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::Bookmark, 14.0, bookmark_color)),
        )
        // 5. Share to Chat + optional Start Now pill
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .when(is_start_now, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-x-start-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(ob.accent_soft())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(3.5))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.accent_text())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.start_editorial_post_action(
                                        post_id_start_bar.clone(),
                                        cx,
                                    );
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                11.5,
                                ob.accent_text(),
                            ))
                            .child(tr_str(lang, "立即开始", "Start")),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-x-share-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.share_editorial_post_to_chat(post_id_share.clone(), cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::Forward, 14.0, ob.text_muted())),
                ),
        );

    right_col = right_col.child(action_bar);

    if is_bot_or_butler_card {
        right_col = right_col.child(
            div()
                .id(SharedString::from(format!(
                    "moment-butler-feedback-row-{id_prefix}-{idx}"
                )))
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-butler-discuss-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.discuss_editorial_post(post_id_butler_discuss.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "聊聊这个", "Discuss")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-butler-act-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(ob.accent_soft())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.accent_text())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.start_editorial_post_action(post_id_butler_act.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "去执行", "Take Action")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-butler-less-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(11.0))
                        .text_color(ob.text_dim())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_butler_moment_less_like_this(
                                    post_id_butler_less.clone(),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "以后少发这类", "Less Like This")),
                ),
        );
    }

    // 3. Inline X-Style Threaded Replies (clean 2px spine, circular 24px avatars, CJK IME reply box)
    if !post.comments.is_empty() || is_commenting {
        right_col = right_col.child(render_x_threaded_replies(
            ws,
            post,
            idx,
            id_prefix,
            mode,
            now_ms,
            is_commenting,
            &pal,
            lang,
            cx,
        ));
    }

    div()
        .id(SharedString::from(format!("moment-card-{id_prefix}-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(if docked { 12.0 } else { 14.0 }))
        .border_b_1()
        .border_color(ob.border_hairline())
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_start()
        .gap(px(if docked { 9.0 } else { 11.0 }))
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-author-avatar-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .pt(px(1.0))
                .hover(|s| s.opacity(0.88))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_moment_profile_album(author_id_avatar.clone(), cx);
                    }),
                )
                .child(author_avatar),
        )
        .child(right_col)
        .into_any_element()
}

/// Renders an X/Twitter-style rounded `12px` media mosaic supporting 1–9 photos:
/// 1-up hero, 2-up split, 3-up (1 tall left + 2 stacked right), 4-up 2×2, and 5–9-up 3-column grid.
#[allow(clippy::too_many_arguments)]
fn render_x_media_mosaic(
    post_id: &str,
    post_idx: usize,
    id_prefix: &str,
    media: &[FeedMomentMedia],
    docked: bool,
    media_base_url: &str,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let count = media.len().min(9);
    if count == 0 {
        return div().into_any_element();
    }

    let make_tile = |m_idx: usize,
                     item: &FeedMomentMedia,
                     height_px: f32,
                     cx: &mut Context<CommunityWorkspace>| {
        let src = resolve_moment_image_source(
            media_base_url,
            item.url.as_deref(),
            item.local_path.as_deref(),
        );
        let has_src = src.is_some();
        let open_ref = item
            .local_path
            .as_deref()
            .filter(|p| std::path::Path::new(p).exists())
            .map(str::to_string)
            .or_else(|| {
                item.url
                    .as_deref()
                    .and_then(super::moments_sync::extract_moment_media_file_id)
                    .and_then(|fid| fabushi_desktop_ui::rich_meta::lookup_local_media_path(&fid))
                    .map(|p| p.to_string_lossy().to_string())
            })
            .or_else(|| resolve_community_media_url(media_base_url, None, item.url.as_deref()))
            .or_else(|| item.url.clone())
            .unwrap_or_default();

        div()
            .id(SharedString::from(format!(
                "moment-img-{id_prefix}-{post_id}-{post_idx}-{m_idx}"
            )))
            .cursor_pointer()
            .flex_1()
            .min_w(px(0.0))
            .h(px(height_px))
            .overflow_hidden()
            .bg(ob.bg_surface_raised())
            .hover(|s| s.opacity(0.92))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if !open_ref.trim().is_empty() {
                        this.emit_action(
                            CommunityWorkspaceAction::OpenMediaLightbox(open_ref.clone()),
                            cx,
                        );
                    }
                }),
            )
            .when_some(src, |el, s| {
                el.child(img(s).size_full().object_fit(ObjectFit::Cover))
            })
            .when(!has_src, |el| {
                el.flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon_rgba(IconName::Camera, 18.0, ob.text_dim()))
            })
    };

    let inner: AnyElement = match count {
        1 => {
            let h = if docked { 176.0 } else { 236.0 };
            div()
                .w_full()
                .flex()
                .child(make_tile(0, &media[0], h, cx))
                .into_any_element()
        }
        2 => {
            let h = if docked { 140.0 } else { 184.0 };
            div()
                .w_full()
                .flex()
                .gap(px(2.5))
                .child(make_tile(0, &media[0], h, cx))
                .child(make_tile(1, &media[1], h, cx))
                .into_any_element()
        }
        3 => {
            let tall_h = if docked { 170.0 } else { 216.0 };
            let half_h = (tall_h - 2.5) * 0.5;
            div()
                .w_full()
                .flex()
                .gap(px(2.5))
                .child(make_tile(0, &media[0], tall_h, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.5))
                        .child(make_tile(1, &media[1], half_h, cx))
                        .child(make_tile(2, &media[2], half_h, cx)),
                )
                .into_any_element()
        }
        4 => {
            let row_h = if docked { 96.0 } else { 126.0 };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.5))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(2.5))
                        .child(make_tile(0, &media[0], row_h, cx))
                        .child(make_tile(1, &media[1], row_h, cx)),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(2.5))
                        .child(make_tile(2, &media[2], row_h, cx))
                        .child(make_tile(3, &media[3], row_h, cx)),
                )
                .into_any_element()
        }
        _ => {
            let row_h = if docked { 78.0 } else { 104.0 };
            let mut grid = div().w_full().flex().flex_col().gap(px(2.5));
            for (r_idx, chunk) in media[..count].chunks(3).enumerate() {
                let mut row = div().w_full().flex().gap(px(2.5));
                for (c_idx, item) in chunk.iter().enumerate() {
                    let m_idx = r_idx * 3 + c_idx;
                    row = row.child(make_tile(m_idx, item, row_h, cx));
                }
                grid = grid.child(row);
            }
            grid.into_any_element()
        }
    };

    div()
        .w_full()
        .min_w(px(0.0))
        .mt(px(3.0))
        .rounded(px(12.0))
        .overflow_hidden()
        .border_1()
        .border_color(ob.border_hairline())
        .child(inner)
        .into_any_element()
}

/// Renders inline X/Twitter-style threaded replies with a `2px` thread spine, circular `24px`
/// reply avatars, `@handle` + reply context, and an inline CJK IME reply box.
#[allow(clippy::too_many_arguments)]
fn render_x_threaded_replies(
    ws: &CommunityWorkspace,
    post: &FeedPost,
    post_idx: usize,
    id_prefix: &str,
    mode: EditorialFeedDisplayMode,
    now_ms: i64,
    is_commenting: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let moments = &ws.state.moments;
    let active_identity = moments.active_identity(is_zh);

    let mut thread_col = div()
        .w_full()
        .min_w(px(0.0))
        .mt(px(4.0))
        .pl(px(10.0))
        .border_l_2()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0));

    // 1. Threaded reply rows
    if !post.comments.is_empty() {
        let replies_expanded = moments.expanded_comments_post_ids.contains(&post.id);
        let total_replies = post.comments.len();
        let shown_count = if replies_expanded || total_replies <= VISIBLE_REPLIES_COLLAPSED_CAP {
            total_replies
        } else {
            VISIBLE_REPLIES_COLLAPSED_CAP
        };
        let hidden_count = total_replies.saturating_sub(shown_count);

        for (c_idx, cmt) in post.comments.iter().take(shown_count).enumerate() {
            let resolved_cmt_actor = moments.resolve_actor(&cmt.author_id, is_zh);
            let cmt_handle = resolved_cmt_actor.display_handle();
            let cmt_avatar = render_moment_actor_avatar(
                &cmt.author_id,
                cmt.author_kind,
                &cmt.author_name,
                &resolved_cmt_actor.avatar_seed,
                cmt.author_avatar_shape
                    .as_deref()
                    .or(resolved_cmt_actor.avatar_shape.as_deref()),
                cmt.author_avatar_color
                    .as_deref()
                    .or(resolved_cmt_actor.avatar_color.as_deref()),
                cmt.author_avatar_url
                    .as_deref()
                    .or(resolved_cmt_actor.avatar_url.as_deref()),
                &ws.media_base_url,
                24.0,
                pal,
            );
            let author_aid_avatar = cmt.author_id.clone();
            let author_aid_name = cmt.author_id.clone();
            let reply_pid = post.id.clone();
            let reply_cid = cmt.id.clone();
            let reply_name = cmt.author_name.clone();
            let del_pid = post.id.clone();
            let del_cid = cmt.id.clone();
            let can_del_cmt = moments.can_delete_comment(post, cmt);
            let cmt_time = format_editorial_relative_time(cmt.created_at_ms, now_ms, is_zh);

            thread_col = thread_col.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-{id_prefix}-{post_idx}-{c_idx}"
                    )))
                    .w_full()
                    .min_w(px(0.0))
                    .cursor_pointer()
                    .rounded(px(8.0))
                    .hover(|s| s.bg(ob.hover()))
                    .px(px(6.0))
                    .py(px(4.0))
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.begin_moment_comment(
                                reply_pid.clone(),
                                Some(reply_cid.clone()),
                                Some(reply_name.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-cmt-avi-{id_prefix}-{post_idx}-{c_idx}"
                            )))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .pt(px(1.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_moment_profile_album(author_aid_avatar.clone(), cx);
                                }),
                            )
                            .child(cmt_avatar),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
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
                                            .gap(px(4.5))
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "moment-cmt-author-{id_prefix}-{post_idx}-{c_idx}"
                                                    )))
                                                    .flex_shrink_0()
                                                    .max_w(px(140.0))
                                                    .truncate()
                                                    .cursor_pointer()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(ob.text_primary())
                                                    .hover(|s| s.opacity(0.80))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.open_moment_profile_album(
                                                                author_aid_name.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(cmt.author_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink()
                                                    .min_w(px(0.0))
                                                    .truncate()
                                                    .text_size(px(11.5))
                                                    .text_color(ob.text_muted())
                                                    .child(cmt_handle),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_dim())
                                                    .child(format!("· {cmt_time}")),
                                            ),
                                    )
                                    .when(can_del_cmt, |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "moment-cmt-del-{id_prefix}-{post_idx}-{c_idx}"
                                                )))
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded_full()
                                                .hover(|s| s.bg(ob.bg_control_hover()))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_dim())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.delete_moment_comment(
                                                            del_pid.clone(),
                                                            del_cid.clone(),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("×"),
                                        )
                                    }),
                            )
                            .when_some(
                                cmt.reply_to_author_name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                |col, target_name| {
                                    col.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .child(format!(
                                                "{} @{target_name}",
                                                tr_str(lang, "回复", "Replying to")
                                            )),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .whitespace_normal()
                                    .overflow_hidden()
                                    .text_size(px(13.0))
                                    .line_height(px(19.0))
                                    .text_color(ob.text_secondary())
                                    .child(cmt.body.clone()),
                            ),
                    ),
            );
        }

        if hidden_count > 0 {
            let pid_more = post.id.clone();
            let more_label = if is_zh {
                format!("查看全部 {total_replies} 条回复")
            } else {
                format!("Show all {total_replies} replies")
            };
            thread_col = thread_col.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-more-{id_prefix}-{post_idx}"
                    )))
                    .cursor_pointer()
                    .pl(px(6.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.accent_text())
                    .hover(|s| s.opacity(0.82))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_comments_expanded(pid_more.clone(), cx);
                        }),
                    )
                    .child(more_label),
            );
        } else if replies_expanded && total_replies > VISIBLE_REPLIES_COLLAPSED_CAP {
            let pid_less = post.id.clone();
            thread_col = thread_col.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-less-{id_prefix}-{post_idx}"
                    )))
                    .cursor_pointer()
                    .pl(px(6.0))
                    .text_size(px(12.0))
                    .text_color(ob.text_muted())
                    .hover(|s| s.text_color(ob.text_primary()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_comments_expanded(pid_less.clone(), cx);
                        }),
                    )
                    .child(tr_str(lang, "收起回复", "Show fewer replies")),
            );
        }
    }

    // 2. Inline X CJK IME Reply Input
    if is_commenting {
        let focused = ws.state.active_input == ActiveCommunityInput::MomentCommentInput;
        let preedit = ws.state.ime_preedit.as_deref();
        let anchor = editorial_ime_anchor(mode);
        let placeholder = match moments.comment_reply_to_name.as_deref() {
            Some(name) if !name.trim().is_empty() => {
                if is_zh {
                    format!("回复 @{name}…")
                } else {
                    format!("Reply to @{name}…")
                }
            }
            _ => tr_str(lang, "发布你的回复…", "Post your reply…").to_string(),
        };
        let can_send = !moments.comment_draft.trim().is_empty();
        let reply_avatar = render_moment_actor_avatar(
            &active_identity.actor_id,
            active_identity.actor_kind,
            &active_identity.display_name,
            &active_identity.avatar_seed,
            active_identity.avatar_shape.as_deref(),
            active_identity.avatar_color.as_deref(),
            active_identity.avatar_url.as_deref(),
            &ws.media_base_url,
            26.0,
            pal,
        );

        thread_col = thread_col.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(2.0))
                .flex()
                .items_center()
                .gap(px(7.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(reply_avatar)
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-cmt-input-{id_prefix}-{post_idx}"
                        )))
                        .flex_1()
                        .min_w(px(0.0))
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded_full()
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if focused {
                            ob.accent()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .cursor_text()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::MomentCommentInput,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &moments.comment_draft,
                            if focused { preedit } else { None },
                            &placeholder,
                            focused,
                            false,
                            false,
                            12.5,
                            anchor,
                            pal,
                        )),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-cmt-send-{id_prefix}-{post_idx}"
                        )))
                        .px(px(12.0))
                        .py(px(5.5))
                        .rounded_full()
                        .bg(if can_send {
                            ob.accent()
                        } else {
                            ob.bg_control()
                        })
                        .when(can_send, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(ob.accent_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.submit_moment_comment(cx);
                                    }),
                                )
                        })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if can_send {
                            rgb(0xFFFFFF)
                        } else {
                            ob.text_dim()
                        })
                        .child(tr_str(lang, "回复", "Reply")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-cmt-cancel-{id_prefix}-{post_idx}"
                        )))
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cancel_moment_comment(cx);
                            }),
                        )
                        .child("×"),
                ),
        );
    }

    thread_col.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_moments_empty_state(
    filtered_out: bool,
    active_tab: MomentsFeedTab,
    active_is_bot: bool,
    butler_status: &MomentsButlerStatusSummary,
    is_generating: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let busy = butler_status.is_organizing || is_generating;
    let (title, subtitle) = if filtered_out {
        match active_tab {
            MomentsFeedTab::ActorPosts => (
                tr_str(lang, "该身份还没有发布过动态", "No posts from this account yet"),
                tr_str(
                    lang,
                    "在上方直接写下第一条动态，或切回「全部动态」查看大家和 AI Bot 的最新分享。",
                    "Compose your first post above, or switch back to For You to browse all updates.",
                ),
            ),
            MomentsFeedTab::Media => (
                tr_str(lang, "暂无图文动态", "No media posts yet"),
                tr_str(
                    lang,
                    "附带图片的动态将会集中显示在这里。",
                    "Posts with photos will appear here.",
                ),
            ),
            MomentsFeedTab::Liked => (
                tr_str(lang, "还没有赞过的动态", "No liked posts yet"),
                tr_str(
                    lang,
                    "点击动态下方的红心即可收藏到「赞过」。",
                    "Tap the heart on any post to save it under Likes.",
                ),
            ),
            MomentsFeedTab::All
            | MomentsFeedTab::CodeScenes
            | MomentsFeedTab::Music
            | MomentsFeedTab::Books
            | MomentsFeedTab::Games
            | MomentsFeedTab::Shop => (
                tr_str(lang, "当前筛选条件下没有动态", "No posts match this filter"),
                tr_str(
                    lang,
                    "切换回「全部」即可查看你、好友与 AI Bot 发布的动态。",
                    "Switch back to All to see posts from you, others, and AI Bots.",
                ),
            ),
        }
    } else {
        (
            tr_str(lang, "动态桌台已就绪", "Living Moments Ready"),
            tr_str(
                lang,
                "你可以直接分享图文动态，或点击「立即整理动态」让 Fabushi 管家汇总正在跟进的任务进展与值得留意的观察。",
                "Share an update above, or tap Organize Feed to let your Fabushi butler surface watched milestones and quiet observations.",
            ),
        )
    };

    let butler_pill_text = if is_zh {
        let mut s = format!(
            "管家跟进 {} 项 · 今日动态 {}/{}",
            butler_status.active_commitments,
            butler_status.moments_today,
            butler_status.moments_cap.max(1)
        );
        if butler_status.quiet_hours_active {
            s.push_str(&format!(" · 勿扰 {}", butler_status.quiet_window_label));
        }
        s
    } else {
        let mut s = format!(
            "Watching {} · Moments {}/{}",
            butler_status.active_commitments,
            butler_status.moments_today,
            butler_status.moments_cap.max(1)
        );
        if butler_status.quiet_hours_active {
            s.push_str(&format!(" · Quiet {}", butler_status.quiet_window_label));
        }
        s
    };

    div()
        .w_full()
        .py(px(46.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(tg_icon_rgba(IconName::ComposePen, 26.0, ob.text_dim()))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(
            div()
                .px(px(10.0))
                .py(px(3.5))
                .rounded_full()
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .text_size(px(11.0))
                .text_color(ob.text_secondary())
                .child(butler_pill_text),
        )
        .child(
            div()
                .max_w(px(340.0))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.5))
                .text_color(ob.text_muted())
                .child(subtitle),
        )
        .child(
            div()
                .pt(px(4.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .when(filtered_out, |row| {
                    row.child(
                        div()
                            .id("moments-empty-reset-filter")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_moment_feed_tab(MomentsFeedTab::All, cx);
                                    this.set_editorial_filter(EditorialFeedFilter::All, cx);
                                }),
                            )
                            .child(tr_str(lang, "查看全部动态", "Show All")),
                    )
                })
                .when(!filtered_out || active_tab == MomentsFeedTab::ActorPosts, |row| {
                    row.child(
                        div()
                            .id("moments-empty-organize-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .when(busy, |el| el.opacity(0.65))
                            .flex()
                            .items_center()
                            .gap(px(4.5))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.trigger_organize_living_moments_now(cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                12.0,
                                rgb(0xFFFFFF),
                            ))
                            .child(if busy {
                                tr_str(lang, "正在整理动态…", "Organizing…")
                            } else {
                                tr_str(lang, "立即整理动态", "Organize Feed Now")
                            }),
                    )
                    .child(
                        div()
                            .id("moments-empty-compose-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_moment_composer(cx);
                                }),
                            )
                            .child(tr_str(lang, "发布第一条动态", "Post First Update")),
                    )
                    .when(active_is_bot, |r| {
                        r.child(
                            div()
                                .id("moments-empty-ask-bot-btn")
                                .cursor_pointer()
                                .px(px(13.0))
                                .py(px(6.0))
                                .rounded_full()
                                .bg(ob.accent_soft())
                                .border_1()
                                .border_color(ob.accent())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .gap(px(4.5))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.ask_active_bot_publish_moment(cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Sparkles,
                                    12.0,
                                    ob.accent_text(),
                                ))
                                .child(tr_str(
                                    lang,
                                    "让该 Bot 总结发动态",
                                    "Ask Bot to Post",
                                )),
                        )
                    })
                }),
        )
        .into_any_element()
}
