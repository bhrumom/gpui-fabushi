//! WeChat-Moments-style unified Social Moments ("动态") timeline renderer.
//!
//! Displays posts authored by Human users (self & others), AI Bots (manual, user-requested,
//! and autonomous experience summaries), and curated Editorial briefings in one clean flat
//! stream with 1–9 image grids, `··` like/comment popovers, WeChat gray likes & comments
//! boxes (`余下 N 条 >`), and inline CJK IME comment inputs.

use std::ops::Range;

use fabushi_harness::feed::{
    FeedActionKind, FeedAttachmentCard, FeedAuthorKind, FeedMomentMedia, FeedPost, FeedPostOrigin,
    FeedSignalKind,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::ui::{notify_caret_activity, render_unified_single_line_input};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed::{
    cached_parse_editorial_body_links, format_editorial_relative_time,
    render_editorial_preview_cards,
};
use super::editorial_feed_cards::render_editorial_attachment_cards;
use super::editorial_feed_controls::{
    EditorialActionKind, EditorialFeedDisplayMode, EditorialFeedFilter, EditorialPreviewCard,
    EditorialSourceLink, editorial_ime_anchor, render_editorial_controls_panel,
    render_editorial_status_banner, render_provider_unavailable_banner,
};
use super::moments_album::render_moments_profile_album;
use super::moments_composer::render_moments_composer;
use super::moments_header::{
    render_moment_actor_avatar, render_moments_cover_banner, resolve_moment_image_source,
};
use super::moments_state::{MomentsSubView, effective_post_author_id};
use super::shared_widgets::resolve_community_media_url;
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

const LONG_BODY_CHAR_LIMIT: usize = 220;
const LONG_BODY_LINE_LIMIT: usize = 6;
const VISIBLE_COMMENTS_COLLAPSED_CAP: usize = 5;

/// Iconic WeChat Moments author/liker/commenter blue-slate link color.
pub(super) fn moments_name_color(pal: &TdesktopThemePalette) -> Rgba {
    if pal.mode.is_dark() {
        rgb(0x7D90A9)
    } else {
        rgb(0x576B95)
    }
}

/// Root renderer for the unified WeChat-Moments-style `动态` surface (Standalone & DockedSidebar).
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

    let column_body: AnyElement = match &moments.sub_view {
        MomentsSubView::ProfileAlbum { actor_id } => {
            render_moments_profile_album(ws, actor_id, mode, cx)
        }
        MomentsSubView::Feed => {
            let active_identity = moments.active_identity(is_zh);
            let active_aid = active_identity.actor_id.clone();

            let visible_posts: Vec<&FeedPost> = moments
                .posts
                .iter()
                .filter(|p| {
                    if p.dismissed {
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

            let mut content = div()
                .w_full()
                .px(px(if docked { 14.0 } else { 20.0 }))
                .pb(px(48.0))
                .flex()
                .flex_col();

            // Collapsible Editorial Brief / AI Generate / Filter / Legacy Community Hub drawer.
            if ed.controls_open {
                content = content.child(render_editorial_controls_panel(ws, mode, cx));
            } else if let Some(ref reason) = ed.provider_unavailable_reason {
                content = content.child(
                    div()
                        .mb(px(12.0))
                        .child(render_provider_unavailable_banner(reason, &pal, lang, cx)),
                );
            } else if let Some((ref notice, is_err)) = ed.status_notice {
                content = content.child(
                    div().mb(px(12.0)).child(render_editorial_status_banner(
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
                content = content.child(
                    div()
                        .mb(px(10.0))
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
                );
            }

            // Inline Moments Composer when open.
            if moments.composer_open {
                content = content.child(render_moments_composer(ws, mode, cx));
            }

            // Quick Bot Insight Bar when acting as a Bot (Per-Bot docked mode or Bot selected in Global mode).
            if active_identity.is_bot() && !moments.composer_open {
                let bot_album_aid = active_identity.actor_id.clone();
                content = content.child(
                    div()
                        .id("moments-bot-quick-bar")
                        .w_full()
                        .mb(px(12.0))
                        .px(px(11.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("moments-bot-quick-ask-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(ob.accent_soft())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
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
                                    12.5,
                                    ob.accent_text(),
                                ))
                                .child(tr_str(
                                    lang,
                                    "让该 Bot 总结发动态",
                                    "Ask Bot to Post Insight",
                                )),
                        )
                        .child(
                            div()
                                .id("moments-bot-quick-album-btn")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .text_size(px(11.5))
                                .text_color(moments_name_color(&pal))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_moment_profile_album(bot_album_aid.clone(), cx);
                                    }),
                                )
                                .child(tr_str(lang, "查看 TA 的相册 ›", "View Album ›")),
                        ),
                );
            }

            // Live generation indicator if editorial generator is running.
            if ed.is_generating {
                content = content.child(
                    div()
                        .w_full()
                        .mb(px(10.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_surface())
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Sparkles,
                            12.0,
                            ob.accent_text(),
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "正在为你生成新动态…",
                                    "Generating fresh feed insight…",
                                )),
                        ),
                );
            }

            // Active non-All filter indicator pill.
            if ed.filter != EditorialFeedFilter::All {
                content = content.child(
                    div()
                        .w_full()
                        .mb(px(10.0))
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

            // Feed stream or clean empty state.
            if visible_posts.is_empty() {
                let filtered_out = moments.posts.iter().any(|p| !p.dismissed)
                    && ed.filter != EditorialFeedFilter::All;
                content = content.child(render_moments_empty_state(
                    filtered_out,
                    active_identity.is_bot(),
                    &pal,
                    lang,
                    cx,
                ));
            } else {
                let mut stream = div().w_full().flex().flex_col();
                for (idx, post) in visible_posts.iter().copied().enumerate() {
                    stream = stream.child(render_moment_feed_card(
                        ws, post, idx, mode, now_ms, is_zh, "feed", cx,
                    ));
                }
                content = content.child(stream);
            }

            div()
                .w_full()
                .flex()
                .flex_col()
                .child(render_moments_cover_banner(ws, mode, cx))
                .child(content)
                .into_any_element()
        }
    };

    let column = div()
        .id(if docked {
            "moments-column-docked"
        } else {
            "moments-column-standalone"
        })
        .w_full()
        .when(!docked, |el| el.max_w(px(620.0)).mx_auto())
        .flex()
        .flex_col()
        .child(column_body);

    let scroll_area = div()
        .id(if docked {
            "moments-scroll-docked"
        } else {
            "moments-scroll-standalone"
        })
        .flex_1()
        .w_full()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .when(!docked, |el| el.track_scroll(&ws.feed_scroll_handle))
        .child(column);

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
        .child(scroll_area)
        .into_any_element()
}

/// Renders a single WeChat-Moments-style post row (reused both in the main Feed stream and
/// when expanding an item inside the Profile Album timeline).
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
    let lang = ws.language_id.as_str();
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let name_color = moments_name_color(&pal);
    let active_identity = moments.active_identity(is_zh);

    let author_id = effective_post_author_id(post);
    let resolved_author = moments.resolve_actor(&author_id, is_zh);
    let author_name = if !post.author_name.trim().is_empty() {
        post.author_name.clone()
    } else {
        resolved_author.display_name.clone()
    };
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
        40.0,
        6.0,
        &pal,
    );

    let is_popover_open = moments.action_popover_post_id.as_deref() == Some(post.id.as_str());
    let is_commenting = moments.commenting_post_id.as_deref() == Some(post.id.as_str());
    let is_liked = moments.is_post_liked_by(post, &active_identity.actor_id);
    let can_delete = moments.can_delete_post(post);
    let rel_time = format_editorial_relative_time(post.created_at_ms, now_ms, is_zh);

    // Optional origin badge
    let origin_badge: Option<(&str, bool)> = match (post.moment_origin, post.author_kind) {
        (FeedPostOrigin::BotAutonomous, _) => Some((tr_str(lang, "自主总结", "Auto Insight"), true)),
        (_, FeedAuthorKind::Bot) => Some(("Bot", true)),
        (FeedPostOrigin::EditorialCurated, FeedAuthorKind::SystemEditorial) => {
            Some((tr_str(lang, "精选", "Briefing"), false))
        }
        _ => None,
    };

    // Body prose with clickable inline links + long-text "全文/收起" collapse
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
            .text_size(px(if docked { 13.5 } else { 14.0 }))
            .line_height(px(if docked { 20.0 } else { 21.5 }))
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
            hs.color = Some(Hsla::from(name_color));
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
                    this.mark_editorial_post_read(pid, view_cx);
                    this.open_editorial_link(url, view_cx);
                });
            }
        });
        div()
            .w_full()
            .min_w(px(0.0))
            .whitespace_normal()
            .text_size(px(if docked { 13.5 } else { 14.0 }))
            .line_height(px(if docked { 20.0 } else { 21.5 }))
            .text_color(ob.text_primary())
            .child(interactive)
            .into_any_element()
    };

    // Show optional headline when present and distinct from the opening of body.
    let trimmed_title = post.title.trim();
    let show_title = !trimmed_title.is_empty()
        && !post.body.trim().starts_with(trimmed_title);

    let author_id_avatar = author_id.clone();
    let author_id_name = author_id.clone();
    let post_id_toggle_body = post.id.clone();
    let post_id_popover = post.id.clone();
    let post_id_like = post.id.clone();
    let post_id_comment = post.id.clone();
    let post_id_del_footer = post.id.clone();
    let post_id_del_pop = post.id.clone();
    let post_id_discuss = post.id.clone();
    let post_id_start = post.id.clone();
    let is_start_now =
        post.action_kind == FeedActionKind::StartNow || post.action_prompt.is_some();

    let mut right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        // Author name + badge + unread dot
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-author-name-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(name_color)
                        .hover(|s| s.opacity(0.82))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_moment_profile_album(author_id_name.clone(), cx);
                            }),
                        )
                        .child(author_name),
                )
                .when_some(origin_badge, |row, (label, is_bot_tone)| {
                    row.child(
                        div()
                            .px(px(5.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if is_bot_tone {
                                ob.accent_soft()
                            } else {
                                ob.bg_control()
                            })
                            .text_size(px(9.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_bot_tone {
                                ob.accent_text()
                            } else {
                                ob.text_muted()
                            })
                            .child(label),
                    )
                })
                .when(!post.is_read, |row| {
                    row.child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(ob.accent()),
                    )
                }),
        );

    if show_title {
        right_col = right_col.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .whitespace_normal()
                .text_size(px(if docked { 13.5 } else { 14.5 }))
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
                .text_color(name_color)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_moment_body_expanded(post_id_toggle_body.clone(), cx);
                    }),
                )
                .child(if body_expanded {
                    tr_str(lang, "收起", "Collapse")
                } else {
                    tr_str(lang, "全文", "Full text")
                }),
        );
    }

    // Optional #tags strip
    if !post.tags.is_empty() {
        let mut tags_row = div().flex().flex_wrap().items_center().gap(px(6.0));
        for tag in &post.tags {
            tags_row = tags_row.child(
                div()
                    .text_size(px(12.0))
                    .text_color(name_color)
                    .child(format!("#{tag}")),
            );
        }
        right_col = right_col.child(tags_row);
    }

    // 1–9 WeChat Image Grid
    if !post.media.is_empty() {
        right_col = right_col.child(render_moments_media_grid(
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

    // Legacy Editorial Preview Cards (preserved seamlessly for curated briefings)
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

    // Footer row: timestamp + delete/discuss links on left; `··` popover & trigger on right
    let popover_bg = if pal.mode.is_dark() {
        rgb(0x38383A)
    } else {
        rgb(0x4C4C4C)
    };
    let white_rgba: Rgba = rgb(0xFFFFFF);
    let heart_red: Rgba = rgb(0xFF4D6D);

    let footer_row = div()
        .relative()
        .w_full()
        .mt(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_dim())
                        .child(rel_time),
                )
                .when(can_delete, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-del-link-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(name_color)
                            .hover(|s| s.text_color(ob.danger()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_moment_post(post_id_del_footer.clone(), cx);
                                }),
                            )
                            .child(tr_str(lang, "删除", "Delete")),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-discuss-link-{id_prefix}-{idx}"
                        )))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .hover(|s| s.text_color(ob.accent_text()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.discuss_editorial_post(post_id_discuss.clone(), cx);
                            }),
                        )
                        .child(tr_str(lang, "讨论", "Discuss")),
                )
                .when(is_start_now, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-start-link-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.accent_text())
                            .hover(|s| s.opacity(0.82))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.start_editorial_post_action(post_id_start.clone(), cx);
                                }),
                            )
                            .child(tr_str(lang, "✨ 立即开始", "✨ Start")),
                    )
                }),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-more-pill-{id_prefix}-{idx}"
                )))
                .flex_shrink_0()
                .cursor_pointer()
                .w(px(30.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .bg(ob.bg_control())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_moment_post_action_popover(post_id_popover.clone(), cx);
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::MoreHorizontal,
                    14.0,
                    name_color,
                )),
        )
        .when(is_popover_open, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-action-popover-{id_prefix}-{idx}"
                    )))
                    .absolute()
                    .right(px(36.0))
                    .top(px(-5.0))
                    .h(px(30.0))
                    .px(px(6.0))
                    .rounded(px(6.0))
                    .bg(popover_bg)
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12))
                    .shadow_md()
                    .whitespace_nowrap()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-pop-like-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .hover(|s| {
                                s.bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.10))
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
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
                                12.5,
                                if is_liked { heart_red } else { white_rgba },
                            ))
                            .child(if is_liked {
                                tr_str(lang, "取消", "Unlike")
                            } else {
                                tr_str(lang, "赞", "Like")
                            }),
                    )
                    .child(
                        div()
                            .w(px(1.0))
                            .h(px(14.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.18)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "moment-pop-comment-{id_prefix}-{idx}"
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .hover(|s| {
                                s.bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.10))
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_moment_comment(
                                        post_id_comment.clone(),
                                        None,
                                        None,
                                        cx,
                                    );
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::MessageCircle,
                                12.5,
                                white_rgba,
                            ))
                            .child(tr_str(lang, "评论", "Comment")),
                    )
                    .when(can_delete && !docked, |pop| {
                        pop.child(
                            div()
                                .w(px(1.0))
                                .h(px(14.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.18)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "moment-pop-del-{id_prefix}-{idx}"
                                )))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(4.0))
                                .hover(|s| {
                                    s.bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.10))
                                })
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .text_size(px(12.0))
                                .text_color(rgb(0xFCA5A5))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_moment_post(post_id_del_pop.clone(), cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Trash,
                                    12.0,
                                    rgb(0xFCA5A5),
                                ))
                                .child(tr_str(lang, "删除", "Delete")),
                        )
                    }),
            )
        });

    right_col = right_col.child(footer_row);

    // Gray Likes & Comments Box (WeChat signature interaction block)
    let has_likes = !post.likes.is_empty();
    let has_comments = !post.comments.is_empty();
    if has_likes || has_comments || is_commenting {
        right_col = right_col.child(render_moments_interaction_box(
            ws,
            post,
            idx,
            id_prefix,
            mode,
            is_commenting,
            &pal,
            lang,
            cx,
        ));
    }

    div()
        .id(SharedString::from(format!("moment-card-{id_prefix}-{idx}")))
        .w_full()
        .py(px(if docked { 12.0 } else { 16.0 }))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_start()
        .gap(px(11.0))
        .child(
            div()
                .id(SharedString::from(format!(
                    "moment-author-avatar-{id_prefix}-{idx}"
                )))
                .cursor_pointer()
                .flex_shrink_0()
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

/// Renders WeChat's 1–9 Moments photo grid (1-up large, 2/4-up 2-column, 3/5–9-up 3-column).
#[allow(clippy::too_many_arguments)]
fn render_moments_media_grid(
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

    let make_tile = |m_idx: usize, item: &FeedMomentMedia, w_px: f32, h_px: f32, cx: &mut Context<CommunityWorkspace>| {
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
                    .and_then(|fid| crate::views::stage::rich_meta::lookup_local_media_path(&fid))
                    .map(|p| p.to_string_lossy().to_string())
            })
            .or_else(|| {
                resolve_community_media_url(media_base_url, None, item.url.as_deref())
            })
            .or_else(|| item.url.clone())
            .unwrap_or_default();

        div()
            .id(SharedString::from(format!(
                "moment-img-{id_prefix}-{post_id}-{post_idx}-{m_idx}"
            )))
            .cursor_pointer()
            .w(px(w_px))
            .h(px(h_px))
            .rounded(px(5.0))
            .overflow_hidden()
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(ob.border_hairline())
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

    if count == 1 {
        let w_px = if docked { 216.0 } else { 256.0 };
        let h_px = if docked { 162.0 } else { 196.0 };
        return div()
            .pt(px(3.0))
            .child(make_tile(0, &media[0], w_px, h_px, cx))
            .into_any_element();
    }

    let cols = if count == 2 || count == 4 { 2 } else { 3 };
    let tile_sz = match (cols, docked) {
        (2, true) => 94.0,
        (2, false) => 114.0,
        (3, true) => 74.0,
        _ => 92.0,
    };

    let mut grid = div().pt(px(3.0)).flex().flex_col().gap(px(4.0));
    for (row_idx, chunk) in media[..count].chunks(cols).enumerate() {
        let mut row = div().flex().items_center().gap(px(4.0));
        for (col_idx, item) in chunk.iter().enumerate() {
            let m_idx = row_idx * cols + col_idx;
            row = row.child(make_tile(m_idx, item, tile_sz, tile_sz, cx));
        }
        grid = grid.child(row);
    }
    grid.into_any_element()
}

/// Renders the WeChat gray Likes & Comments interaction box beneath a Moment post.
#[allow(clippy::too_many_arguments)]
fn render_moments_interaction_box(
    ws: &CommunityWorkspace,
    post: &FeedPost,
    post_idx: usize,
    id_prefix: &str,
    mode: EditorialFeedDisplayMode,
    is_commenting: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let name_color = moments_name_color(pal);
    let moments = &ws.state.moments;
    let has_likes = !post.likes.is_empty();
    let has_comments = !post.comments.is_empty();

    let mut box_el = div()
        .w_full()
        .mt(px(4.0))
        .rounded(px(5.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .overflow_hidden();

    // 1. Likes row
    if has_likes {
        let mut likes_row = div()
            .w_full()
            .px(px(9.0))
            .py(px(6.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                div().pr(px(2.0)).child(openbot_stage_icon(
                    OpenBotStageIcon::Heart,
                    12.0,
                    name_color,
                )),
            );

        let total_likes = post.likes.len();
        for (l_idx, like) in post.likes.iter().enumerate() {
            let aid = like.actor_id.clone();
            let suffix = if l_idx + 1 < total_likes { ", " } else { "" };
            likes_row = likes_row.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-liker-{id_prefix}-{post_idx}-{l_idx}"
                    )))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(name_color)
                    .hover(|s| s.opacity(0.8))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_moment_profile_album(aid.clone(), cx);
                        }),
                    )
                    .child(format!("{}{}", like.actor_name, suffix)),
            );
        }
        box_el = box_el.child(likes_row);
    }

    if has_likes && (has_comments || is_commenting) {
        box_el = box_el.child(div().w_full().h(px(1.0)).bg(ob.border_hairline()));
    }

    // 2. Comments list with `余下 N 条 >` collapse when > 5
    if has_comments {
        let comments_expanded = moments.expanded_comments_post_ids.contains(&post.id);
        let total_comments = post.comments.len();
        let shown_count = if comments_expanded || total_comments <= VISIBLE_COMMENTS_COLLAPSED_CAP {
            total_comments
        } else {
            VISIBLE_COMMENTS_COLLAPSED_CAP
        };
        let hidden_count = total_comments.saturating_sub(shown_count);

        let mut cmt_list = div()
            .w_full()
            .px(px(9.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.5));

        for (c_idx, cmt) in post.comments.iter().take(shown_count).enumerate() {
            let author_aid = cmt.author_id.clone();
            let reply_pid = post.id.clone();
            let reply_cid = cmt.id.clone();
            let reply_name = cmt.author_name.clone();
            let del_pid = post.id.clone();
            let del_cid = cmt.id.clone();
            let can_del_cmt = moments.can_delete_comment(post, cmt);

            cmt_list = cmt_list.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-{id_prefix}-{post_idx}-{c_idx}"
                    )))
                    .w_full()
                    .cursor_pointer()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .px(px(3.0))
                    .py(px(1.5))
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(6.0))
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
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "moment-cmt-author-{id_prefix}-{post_idx}-{c_idx}"
                                    )))
                                    .cursor_pointer()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(name_color)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_moment_profile_album(author_aid.clone(), cx);
                                        }),
                                    )
                                    .child(cmt.author_name.clone()),
                            )
                            .when_some(
                                cmt.reply_to_author_name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                |row, target_name| {
                                    row.child(
                                        div()
                                            .px(px(3.0))
                                            .text_color(ob.text_muted())
                                            .child(tr_str(lang, "回复", "replied")),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(name_color)
                                            .child(target_name),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .text_color(ob.text_secondary())
                                    .child(format!(": {}", cmt.body)),
                            ),
                    )
                    .when(can_del_cmt, |row| {
                        row.child(
                            div()
                                .id(SharedString::from(format!(
                                    "moment-cmt-del-{id_prefix}-{post_idx}-{c_idx}"
                                )))
                                .cursor_pointer()
                                .px(px(4.0))
                                .text_size(px(11.0))
                                .text_color(ob.text_dim())
                                .hover(|s| s.text_color(ob.danger()))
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
            );
        }

        if hidden_count > 0 {
            let pid_more = post.id.clone();
            let more_label = if lang.starts_with("zh") {
                format!("余下 {hidden_count} 条 >")
            } else {
                format!("{hidden_count} more comments >")
            };
            cmt_list = cmt_list.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-more-{id_prefix}-{post_idx}"
                    )))
                    .cursor_pointer()
                    .pt(px(2.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(name_color)
                    .hover(|s| s.opacity(0.8))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_comments_expanded(pid_more.clone(), cx);
                        }),
                    )
                    .child(more_label),
            );
        } else if comments_expanded && total_comments > VISIBLE_COMMENTS_COLLAPSED_CAP {
            let pid_less = post.id.clone();
            cmt_list = cmt_list.child(
                div()
                    .id(SharedString::from(format!(
                        "moment-cmt-less-{id_prefix}-{post_idx}"
                    )))
                    .cursor_pointer()
                    .pt(px(2.0))
                    .text_size(px(11.5))
                    .text_color(ob.text_dim())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_comments_expanded(pid_less.clone(), cx);
                        }),
                    )
                    .child(tr_str(lang, "收起评论", "Show fewer")),
            );
        }

        box_el = box_el.child(cmt_list);
    }

    // 3. Inline CJK IME Comment Input Box
    if is_commenting {
        let focused = ws.state.active_input == ActiveCommunityInput::MomentCommentInput;
        let preedit = ws.state.ime_preedit.as_deref();
        let anchor = editorial_ime_anchor(mode);
        let placeholder = match moments.comment_reply_to_name.as_deref() {
            Some(name) if !name.trim().is_empty() => {
                if lang.starts_with("zh") {
                    format!("回复 {name}…")
                } else {
                    format!("Reply to {name}…")
                }
            }
            _ => tr_str(lang, "评论…", "Write a comment…").to_string(),
        };
        let can_send = !moments.comment_draft.trim().is_empty();

        if has_comments {
            box_el = box_el.child(div().w_full().h(px(1.0)).bg(ob.border_hairline()));
        }

        box_el = box_el.child(
            div()
                .w_full()
                .px(px(8.0))
                .py(px(7.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-cmt-input-{id_prefix}-{post_idx}"
                        )))
                        .flex_1()
                        .min_w(px(0.0))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_canvas())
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
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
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
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if can_send {
                            rgb(0xFFFFFF)
                        } else {
                            ob.text_dim()
                        })
                        .child(tr_str(lang, "发送", "Send")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "moment-cmt-cancel-{id_prefix}-{post_idx}"
                        )))
                        .cursor_pointer()
                        .px(px(4.0))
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

    box_el.into_any_element()
}

fn render_moments_empty_state(
    filtered_out: bool,
    active_is_bot: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .py(px(44.0))
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(tg_icon_rgba(IconName::Camera, 28.0, ob.text_dim()))
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(if filtered_out {
                    tr_str(lang, "当前筛选条件下没有动态", "No moments match this filter")
                } else {
                    tr_str(lang, "还没有动态内容", "No Moments yet")
                }),
        )
        .child(
            div()
                .max_w(px(340.0))
                .text_center()
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(ob.text_muted())
                .child(if filtered_out {
                    tr_str(
                        lang,
                        "切换回「全部」即可查看你、好友与 AI Bot 发布的动态。",
                        "Switch back to All to see Moments from you, others, and AI Bots.",
                    )
                } else {
                    tr_str(
                        lang,
                        "点击右上角相机图标发布图文动态，或让你的 AI Bot 总结最新工作与踩坑经验分享到这里。",
                        "Tap the camera icon above to share photos & notes, or let your AI Bots share work insights here.",
                    )
                }),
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
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_editorial_filter(EditorialFeedFilter::All, cx);
                                }),
                            )
                            .child(tr_str(lang, "查看全部动态", "Show All")),
                    )
                })
                .when(!filtered_out, |row| {
                    row.child(
                        div()
                            .id("moments-empty-compose-btn")
                            .cursor_pointer()
                            .px(px(13.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_moment_composer(cx);
                                }),
                            )
                            .child(tr_str(lang, "发布第一条动态", "Post First Moment")),
                    )
                    .when(active_is_bot, |r| {
                        r.child(
                            div()
                                .id("moments-empty-ask-bot-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .border_1()
                                .border_color(ob.border_hairline())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.ask_active_bot_publish_moment(cx);
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "✨ 让该 Bot 总结发动态",
                                    "✨ Ask Bot to Post",
                                )),
                        )
                    })
                }),
        )
        .into_any_element()
}
