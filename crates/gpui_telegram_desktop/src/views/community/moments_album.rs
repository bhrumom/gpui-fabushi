//! WeChat-Moments-style Profile Album Timeline View (`今天` + camera compose tile,
//! chronological `DD MM月` date-grouped rows, thumbnail/collage previews, inline post expand).

use chrono::{Datelike, Local};
use fabushi_harness::feed::{FeedAuthorKind, FeedMomentMedia, FeedPost};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_composer::render_moments_composer;
use super::moments_header::{render_moments_cover_banner, resolve_moment_image_source};
use super::moments_state::group_album_posts_by_date;
use super::moments_view::{moments_name_color, render_moment_feed_card};
use super::workspace::CommunityWorkspace;

/// Renders the WeChat-style personal or Bot Profile Album timeline.
pub(super) fn render_moments_profile_album(
    ws: &CommunityWorkspace,
    actor_id: &str,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let current_year = Local::now().year();

    let active_identity = moments.active_identity(is_zh);
    let album_actor = moments.resolve_actor(actor_id, is_zh);
    let is_own_album = album_actor.actor_id == active_identity.actor_id;
    let is_controlled_bot_album = album_actor.actor_kind == FeedAuthorKind::Bot
        && moments.is_controlled_actor(&album_actor.actor_id);

    let date_groups = group_album_posts_by_date(&moments.posts, actor_id, now_ms);
    let gutter_w = if docked { 56.0 } else { 68.0 };
    let side_pad = if docked { 14.0 } else { 20.0 };

    let mut body = div()
        .w_full()
        .px(px(side_pad))
        .pb(px(48.0))
        .flex()
        .flex_col()
        .gap(px(14.0));

    // Inline composer when opened from the `今天` camera tile or top-right camera button
    if moments.composer_open {
        body = body.child(render_moments_composer(ws, mode, cx));
    }

    // Quick "✨ 让该 Bot 总结发动态" trigger when viewing a controlled Bot's album
    if is_controlled_bot_album && !moments.composer_open {
        let target_bot_id = album_actor.bot_id;
        let target_chat_id = album_actor.chat_id;
        let target_name = album_actor.display_name.clone();
        body = body.child(
            div()
                .w_full()
                .px(px(11.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ob.text_secondary())
                        .child(if is_zh {
                            format!("{} 的专属动态相册", target_name)
                        } else {
                            format!("{}'s Moments Album", target_name)
                        }),
                )
                .child(
                    div()
                        .id("moments-album-ask-bot-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .bg(ob.accent_soft())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.accent_text())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(bid) = target_bot_id {
                                    this.ask_specific_bot_publish_moment(
                                        bid,
                                        target_chat_id,
                                        target_name.clone(),
                                        cx,
                                    );
                                } else {
                                    this.ask_active_bot_publish_moment(cx);
                                }
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Sparkles,
                            12.0,
                            ob.accent_text(),
                        ))
                        .child(tr_str(lang, "让该 Bot 总结发动态", "Ask Bot to Post")),
                ),
        );
    }

    // WeChat signature `今天` + 76×76 Camera Compose Tile when viewing own active album
    if is_own_album {
        body = body.child(
            div()
                .id("moments-album-today-row")
                .w_full()
                .pt(px(4.0))
                .flex()
                .items_start()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(gutter_w))
                        .flex_shrink_0()
                        .pt(px(2.0))
                        .text_size(px(if docked { 18.0 } else { 20.0 }))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "今天", "Today")),
                )
                .child(
                    div()
                        .id("moments-album-camera-tile")
                        .cursor_pointer()
                        .w(px(76.0))
                        .h(px(76.0))
                        .rounded(px(5.0))
                        .bg(ob.bg_surface_raised())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_moment_composer(cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::Camera, 24.0, ob.text_muted())),
                ),
        );
    }

    // Chronological date-grouped entries (`DD MM月`)
    if date_groups.is_empty() {
        body = body.child(
            div()
                .w_full()
                .py(px(36.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(tr_str(lang, "还没有发布过动态", "No moments posted yet")),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ob.text_dim())
                        .child(if is_own_album {
                            tr_str(
                                lang,
                                "点击上方相机方块即可记录第一条动态",
                                "Tap the camera tile above to post your first Moment",
                            )
                        } else {
                            tr_str(
                                lang,
                                "TA 发布的动态将会按时间线展示在这里",
                                "Moments shared by this actor will appear here chronologically",
                            )
                        }),
                ),
        );
    } else {
        let mut last_rendered_year = current_year;
        for (g_idx, group) in date_groups.iter().enumerate() {
            if group.year != last_rendered_year {
                last_rendered_year = group.year;
                body = body.child(
                    div()
                        .w_full()
                        .pt(px(8.0))
                        .text_size(px(19.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            format!("{}年", group.year)
                        } else {
                            group.year.to_string()
                        }),
                );
            }

            // Left date gutter: `今天` / `昨天` / WeChat signature `04 11月`
            let date_gutter: AnyElement = if group.is_today {
                div()
                    .w(px(gutter_w))
                    .flex_shrink_0()
                    .pt(px(2.0))
                    .text_size(px(if is_own_album { 12.0 } else { 18.0 }))
                    .font_weight(if is_own_album {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::BOLD
                    })
                    .text_color(if is_own_album {
                        ob.text_muted()
                    } else {
                        ob.text_primary()
                    })
                    .child(if is_own_album {
                        tr_str(lang, "今日", "Today")
                    } else {
                        tr_str(lang, "今天", "Today")
                    })
                    .into_any_element()
            } else if group.is_yesterday {
                div()
                    .w(px(gutter_w))
                    .flex_shrink_0()
                    .pt(px(2.0))
                    .text_size(px(if docked { 16.0 } else { 18.0 }))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(lang, "昨天", "Yest."))
                    .into_any_element()
            } else {
                let day_str = format!("{:02}", group.day);
                let month_str = if is_zh {
                    format!("{}月", group.month)
                } else {
                    format!("/{:02}", group.month)
                };
                div()
                    .w(px(gutter_w))
                    .flex_shrink_0()
                    .flex()
                    .items_baseline()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(if docked { 19.0 } else { 22.0 }))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ob.text_primary())
                            .child(day_str),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_secondary())
                            .child(month_str),
                    )
                    .into_any_element()
            };

            let mut posts_col = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(8.0));
            for (item_i, &post_idx) in group.post_indices.iter().enumerate() {
                let Some(post) = moments.posts.get(post_idx) else {
                    continue;
                };
                let is_expanded = moments.expanded_album_post_id.as_deref() == Some(post.id.as_str());
                if is_expanded {
                    let pid_collapse = post.id.clone();
                    posts_col = posts_col.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "moments-album-collapse-{g_idx}-{item_i}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .hover(|s| s.bg(ob.hover()))
                                            .text_size(px(11.0))
                                            .text_color(moments_name_color(&pal))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_album_post_expanded(
                                                        pid_collapse.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(lang, "收起详情", "Collapse")),
                                    ),
                            )
                            .child(render_moment_feed_card(
                                ws, post, post_idx, mode, now_ms, is_zh, "album", cx,
                            )),
                    );
                } else {
                    posts_col = posts_col.child(render_album_compact_row(
                        post,
                        g_idx,
                        item_i,
                        &ws.media_base_url,
                        &pal,
                        lang,
                        cx,
                    ));
                }
            }

            body = body.child(
                div()
                    .id(SharedString::from(format!("moments-album-group-{g_idx}")))
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .child(date_gutter)
                    .child(posts_col),
            );
        }
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .child(render_moments_cover_banner(ws, mode, cx))
        .child(body)
        .into_any_element()
}

fn render_album_compact_row(
    post: &FeedPost,
    g_idx: usize,
    item_i: usize,
    media_base_url: &str,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let pid = post.id.clone();

    let summary_text = if !post.title.trim().is_empty() && !post.body.trim().starts_with(post.title.trim()) {
        format!("{} · {}", post.title.trim(), post.body.trim())
    } else {
        post.body.trim().to_string()
    };
    let like_cnt = post.likes.len();
    let cmt_cnt = post.comments.len();

    if !post.media.is_empty() {
        let thumb = render_album_media_collage(&post.media, media_base_url, pal);
        let photo_badge = if post.media.len() > 1 {
            Some(if is_zh {
                format!("共 {} 张", post.media.len())
            } else {
                format!("{} photos", post.media.len())
            })
        } else {
            None
        };

        return div()
            .id(SharedString::from(format!(
                "moments-album-item-{g_idx}-{item_i}"
            )))
            .cursor_pointer()
            .w_full()
            .rounded(px(6.0))
            .hover(|s| s.bg(ob.hover()))
            .p(px(4.0))
            .flex()
            .items_start()
            .gap(px(10.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_album_post_expanded(pid.clone(), cx);
                }),
            )
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h(px(68.0))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(18.5))
                            .text_color(ob.text_primary())
                            .line_clamp(2)
                            .child(summary_text),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(11.0))
                            .text_color(ob.text_dim())
                            .when_some(photo_badge, |row, lbl| row.child(lbl))
                            .when(like_cnt > 0, |row| row.child(format!("♡ {like_cnt}")))
                            .when(cmt_cnt > 0, |row| row.child(format!("💬 {cmt_cnt}"))),
                    ),
            )
            .into_any_element();
    }

    // Text-only Moments album strip (subtle WeChat gray surface)
    div()
        .id(SharedString::from(format!(
            "moments-album-text-item-{g_idx}-{item_i}"
        )))
        .cursor_pointer()
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(5.0))
        .bg(ob.bg_surface_raised())
        .hover(|s| s.bg(ob.bg_control_hover()))
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(5.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_album_post_expanded(pid.clone(), cx);
            }),
        )
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(ob.text_primary())
                .line_clamp(3)
                .child(summary_text),
        )
        .when(like_cnt > 0 || cmt_cnt > 0, |col| {
            col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_dim())
                    .when(like_cnt > 0, |row| row.child(format!("♡ {like_cnt}")))
                    .when(cmt_cnt > 0, |row| row.child(format!("💬 {cmt_cnt}"))),
            )
        })
        .into_any_element()
}

/// Renders a 68×68 single thumbnail or 2×2 mini-collage for multi-photo album items.
fn render_album_media_collage(
    media: &[FeedMomentMedia],
    media_base_url: &str,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let box_sz = 68.0;

    if media.len() == 1 {
        let src = resolve_moment_image_source(
            media_base_url,
            media[0].url.as_deref(),
            media[0].local_path.as_deref(),
        );
        let has_src = src.is_some();
        return div()
            .w(px(box_sz))
            .h(px(box_sz))
            .flex_shrink_0()
            .rounded(px(4.0))
            .overflow_hidden()
            .bg(ob.bg_surface_raised())
            .when_some(src, |el, s| {
                el.child(img(s).size_full().object_fit(ObjectFit::Cover))
            })
            .when(!has_src, |el| {
                el.flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon_rgba(IconName::Camera, 18.0, ob.text_dim()))
            })
            .into_any_element();
    }

    let cell_sz = 33.0;
    let render_cell = |m: &FeedMomentMedia| {
        let src = resolve_moment_image_source(
            media_base_url,
            m.url.as_deref(),
            m.local_path.as_deref(),
        );
        div()
            .w(px(cell_sz))
            .h(px(cell_sz))
            .overflow_hidden()
            .bg(ob.bg_control())
            .when_some(src, |el, s| {
                el.child(img(s).size_full().object_fit(ObjectFit::Cover))
            })
    };

    let mut top_row = div().flex().gap(px(2.0)).child(render_cell(&media[0]));
    if media.len() > 1 {
        top_row = top_row.child(render_cell(&media[1]));
    }
    let mut collage = div()
        .w(px(box_sz))
        .h(px(box_sz))
        .flex_shrink_0()
        .rounded(px(4.0))
        .overflow_hidden()
        .bg(ob.bg_surface_raised())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(top_row);

    if media.len() > 2 {
        let mut bot_row = div().flex().gap(px(2.0)).child(render_cell(&media[2]));
        if media.len() > 3 {
            bot_row = bot_row.child(render_cell(&media[3]));
        }
        collage = collage.child(bot_row);
    }

    collage.into_any_element()
}
