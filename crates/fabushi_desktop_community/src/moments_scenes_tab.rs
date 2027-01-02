//! Integrated Code Scenes (`代码场景`) tab inside Fabushi Moments (`动态`).
//!
//! Displays only real published `CodeSceneDto` items bound to their publishing Bot/author,
//! matching the minimalist Moments showcase aesthetic:
//! - Clean top action row (`+ 发布代码场景`, `沉浸刷`, `全部 / 我的`, `刷新`)
//! - Real Bot avatar + `@BotName` + `BOT` badge + title + runtime pill + real engagement counts
//! - Clicking any card enters the full-screen Douyin-style immersive vertical viewer on that scene.

use fabushi_harness::feed::FeedAuthorKind;
use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::fabushi_scenes_contracts::CodeSceneDto;

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::shared_helpers::ImmersiveFeedFilter;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_header::{
    render_moment_actor_avatar, render_moments_action_link, render_moments_refresh_chip,
    resolve_moment_image_source,
};
use super::moments_state::MomentsWorksFilter;
use super::shared_widgets::format_compact_count;
use super::state::CommunityWorkspaceAction;
use super::workspace::CommunityWorkspace;

/// Renders the integrated Moments `代码场景` tab body directly below the underline tabs bar.
pub(super) fn render_moments_scenes_tab(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let side_pad = if docked { 12.0 } else { 16.0 };
    let moments = &ws.state.moments;
    let scoped_actor = moments.scoped_works_actor(is_zh);
    let is_actor_scoped = scoped_actor.is_some();
    let can_author = moments.can_author_works_in_current_view(is_zh);
    let author_identity = moments.works_author_identity(is_zh);
    let active_actor_id = author_identity.actor_id.clone();

    let visible_scenes = moments.visible_code_scenes(is_zh);

    let mut root = div()
        .id("moments-scenes-tab-root")
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas())
        .child(render_scenes_action_row(
            moments.code_scenes_filter,
            is_actor_scoped,
            can_author,
            moments.code_scenes_loading,
            active_actor_id.clone(),
            side_pad,
            &pal,
            lang,
            cx,
        ));

    if moments.code_scenes_loading && moments.code_scenes.is_empty() {
        root = root.child(
            div()
                .w_full()
                .py(px(44.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(ob.text_muted())
                .child(tr_str(lang, "正在加载代码场景…", "Loading code scenes…")),
        );
    } else if visible_scenes.is_empty() {
        root = root.child(render_scenes_empty_state(
            !is_actor_scoped
                && moments.code_scenes_filter == MomentsWorksFilter::Mine
                && !moments.code_scenes.is_empty(),
            can_author,
            active_actor_id,
            &pal,
            lang,
            cx,
        ));
    } else {
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
        for (idx, scene) in visible_scenes.iter().copied().enumerate() {
            list = list.child(render_scene_card(
                ws,
                scene,
                idx,
                side_pad,
                &pal,
                lang,
                is_zh,
                cx,
            ));
        }
        root = root.child(list);
    }

    root.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_scenes_action_row(
    filter: MomentsWorksFilter,
    is_actor_scoped: bool,
    can_author: bool,
    loading: bool,
    active_actor_id: String,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_mine = filter == MomentsWorksFilter::Mine;
    let publish_actor = active_actor_id;

    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(10.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(12.0))
                .when(can_author, |row| {
                    row.child(render_moments_action_link(
                        "moments-scenes-publish-btn",
                        tr_str(lang, "+ 发布代码场景", "+ Publish Scene"),
                        false,
                        false,
                        pal,
                        Box::new(move |this, cx| {
                            this.emit_action(
                                CommunityWorkspaceAction::OpenPublishCodeScene {
                                    actor_id: Some(publish_actor.clone()),
                                },
                                cx,
                            );
                        }),
                        cx,
                    ))
                })
                .child(
                    div()
                        .id("moments-scenes-immersive-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(ob.accent_soft())
                        .border_1()
                        .border_color(ob.accent())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .items_center()
                        .gap(px(4.5))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.accent_text())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.emit_action(
                                    CommunityWorkspaceAction::OpenImmersiveBrowse {
                                        filter: ImmersiveFeedFilter::CodeScenes,
                                        focus_item_id: None,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tg_icon_rgba(IconName::HubScenes, 12.5, ob.accent_text()))
                        .child(tr_str(lang, "沉浸刷", "Swipe Feed")),
                )
                .when(!is_actor_scoped, |row| {
                    row.child(render_moments_action_link(
                        "moments-scenes-filter-toggle",
                        if is_mine {
                            tr_str(lang, "全部场景", "All Scenes")
                        } else {
                            tr_str(lang, "我的场景", "My Scenes")
                        },
                        is_mine,
                        is_mine,
                        pal,
                        Box::new(|this, cx| {
                            this.state.moments.code_scenes_filter =
                                match this.state.moments.code_scenes_filter {
                                    MomentsWorksFilter::All => MomentsWorksFilter::Mine,
                                    MomentsWorksFilter::Mine => MomentsWorksFilter::All,
                                };
                            cx.notify();
                        }),
                        cx,
                    ))
                }),
        )
        .child(render_moments_refresh_chip(
            "moments-scenes-refresh-btn",
            CommunityWorkspaceAction::RefreshCodeScenes,
            loading,
            pal,
            lang,
            cx,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_scene_card(
    ws: &CommunityWorkspace,
    scene: &CodeSceneDto,
    idx: usize,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let moments = &ws.state.moments;
    let is_bot =
        scene.author_kind.eq_ignore_ascii_case("bot") || scene.author_bot_id.is_some();
    let resolved_actor = moments.resolve_actor(&scene.author_actor_id, is_zh);
    let author_kind = if is_bot {
        FeedAuthorKind::Bot
    } else {
        FeedAuthorKind::Human
    };
    let author_name = if !scene.author_name.trim().is_empty() {
        scene.author_name.clone()
    } else {
        resolved_actor.display_name.clone()
    };
    let author_handle = if !scene.author_handle.trim().is_empty() {
        let h = scene.author_handle.trim();
        if h.starts_with('@') {
            h.to_string()
        } else {
            format!("@{h}")
        }
    } else {
        resolved_actor.display_handle()
    };
    let avatar_seed = if !resolved_actor.avatar_seed.trim().is_empty() {
        resolved_actor.avatar_seed.clone()
    } else if let Some(bid) = scene.author_bot_id {
        format!("bot-{bid}")
    } else {
        scene.author_actor_id.clone()
    };
    let avatar_shape = scene
        .author_avatar_shape
        .as_deref()
        .or(resolved_actor.avatar_shape.as_deref());
    let avatar_color = scene
        .author_avatar_color
        .as_deref()
        .or(resolved_actor.avatar_color.as_deref());
    let avatar_url = scene
        .author_avatar_url
        .as_deref()
        .or(resolved_actor.avatar_url.as_deref());

    let author_avatar = render_moment_actor_avatar(
        &scene.author_actor_id,
        author_kind,
        &author_name,
        &avatar_seed,
        avatar_shape,
        avatar_color,
        avatar_url,
        &ws.media_base_url,
        22.0,
        pal,
    );

    let cover_src =
        resolve_moment_image_source(&ws.media_base_url, scene.cover_image_url.as_deref(), None);
    let has_cover = cover_src.is_some();
    let summary_text = if !scene.subtitle.trim().is_empty() {
        scene.subtitle.trim().to_string()
    } else {
        scene.description.trim().to_string()
    };

    let scene_id_row = scene.id.clone();
    let scene_id_cta = scene.id.clone();
    let author_bot_id = scene.author_bot_id.or(resolved_actor.bot_id);
    let author_actor_id = scene.author_actor_id.clone();

    let cover_box = div()
        .w(px(64.0))
        .h(px(80.0))
        .flex_shrink_0()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(rgb(0x0B0F1A))
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .when_some(cover_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!has_cover, |el| {
            el.child(tg_icon_rgba(IconName::HubScenes, 20.0, rgb(0x38BDF8)))
                .child(
                    div()
                        .px(px(4.0))
                        .text_size(px(9.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x94A3B8))
                        .truncate()
                        .child(scene.runtime_kind.badge_label()),
                )
        });

    let mut tags_row = div().flex().items_center().flex_wrap().gap(px(6.0));
    for tag in scene.tags.iter().take(3) {
        tags_row = tags_row.child(
            div()
                .text_size(px(11.0))
                .text_color(ob.accent_text())
                .child(format!("#{tag}")),
        );
    }

    div()
        .id(SharedString::from(format!("moments-scene-card-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .cursor_pointer()
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_canvas())
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.emit_action(
                    CommunityWorkspaceAction::OpenImmersiveBrowse {
                        filter: ImmersiveFeedFilter::CodeScenes,
                        focus_item_id: Some(scene_id_row.clone()),
                    },
                    cx,
                );
            }),
        )
        .child(cover_box)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.5))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "moments-scene-author-{idx}"
                                )))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .min_w(px(0.0))
                                .hover(|s| s.opacity(0.82))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(bid) = author_bot_id.filter(|&id| id > 0) {
                                            this.emit_action(
                                                CommunityWorkspaceAction::OpenDmWithActor {
                                                    linked_user_id: bid,
                                                },
                                                cx,
                                            );
                                        } else {
                                            this.open_moment_profile_album(
                                                author_actor_id.clone(),
                                                cx,
                                            );
                                        }
                                    }),
                                )
                                .child(author_avatar)
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(author_name),
                                )
                                .when(is_bot, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(4.5))
                                            .py(px(0.5))
                                            .rounded(px(4.0))
                                            .bg(ob.accent_soft())
                                            .text_size(px(9.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(ob.accent_text())
                                            .child("BOT"),
                                    )
                                })
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(author_handle),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(14.5))
                                .line_height(px(19.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ob.text_primary())
                                .child(scene.title.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(scene.runtime_kind.badge_label()),
                        ),
                )
                .when(!summary_text.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .child(summary_text),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(10.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .child(openbot_stage_icon(
                                    if scene.liked_by_me {
                                        OpenBotStageIcon::HeartFilled
                                    } else {
                                        OpenBotStageIcon::Heart
                                    },
                                    11.5,
                                    if scene.liked_by_me {
                                        rgb(0xF91880)
                                    } else {
                                        ob.text_muted()
                                    },
                                ))
                                .child(format_compact_count(scene.likes_count.max(0))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::MessageCircle,
                                    11.5,
                                    ob.text_muted(),
                                ))
                                .child(format_compact_count(scene.comments_count.max(0))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .child(tg_icon_rgba(
                                    IconName::Bookmark,
                                    11.0,
                                    if scene.bookmarked_by_me {
                                        ob.accent_text()
                                    } else {
                                        ob.text_muted()
                                    },
                                ))
                                .child(format_compact_count(scene.bookmarks_count.max(0))),
                        )
                        .when(!scene.tags.is_empty(), |row| row.child(tags_row)),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("moments-scene-open-btn-{idx}")))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(11.0))
                .py(px(6.0))
                .rounded_full()
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.emit_action(
                            CommunityWorkspaceAction::OpenImmersiveBrowse {
                                filter: ImmersiveFeedFilter::CodeScenes,
                                focus_item_id: Some(scene_id_cta.clone()),
                            },
                            cx,
                        );
                    }),
                )
                .child(tr_str(lang, "沉浸体验", "Play")),
        )
        .into_any_element()
}

fn render_scenes_empty_state(
    filtered_empty: bool,
    can_author: bool,
    active_actor_id: String,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let title = if filtered_empty {
        tr_str(lang, "你还没有发布过代码场景", "No code scenes from you yet")
    } else {
        tr_str(lang, "暂无代码场景", "No Code Scenes yet")
    };
    let subtitle = if filtered_empty {
        tr_str(
            lang,
            "切换回「全部场景」浏览其他作品，或用你的 Bot 发布一个互动代码场景。",
            "Switch to All Scenes to browse others, or publish your first scene via your Bot.",
        )
    } else if !can_author {
        tr_str(
            lang,
            "该主页暂未发布公开代码场景。",
            "This profile has not published any public code scenes yet.",
        )
    } else {
        tr_str(
            lang,
            "用你的 Bot 发布第一个互动代码场景，即可像刷抖音一样全屏沉浸浏览。",
            "Publish your first interactive Code Scene via your Bot to swipe full-screen.",
        )
    };

    div()
        .id("moments-scenes-empty-state")
        .w_full()
        .py(px(48.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(tg_icon_rgba(IconName::HubScenes, 28.0, ob.text_dim()))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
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
                .pt(px(6.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .when(filtered_empty, |row| {
                    row.child(
                        div()
                            .id("moments-scenes-empty-show-all")
                            .cursor_pointer()
                            .px(px(13.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.moments.code_scenes_filter = MomentsWorksFilter::All;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "查看全部场景", "Show All Scenes")),
                    )
                })
                .when(can_author, |row| {
                    row.child(
                        div()
                            .id("moments-scenes-empty-publish-btn")
                            .cursor_pointer()
                            .px(px(15.0))
                            .py(px(6.5))
                            .rounded_full()
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenPublishCodeScene {
                                            actor_id: Some(active_actor_id.clone()),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "+ 发布代码场景", "+ Publish Code Scene")),
                    )
                }),
        )
        .into_any_element()
}
