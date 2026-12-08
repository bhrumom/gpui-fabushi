//! X/Twitter-style Profile Home Page for any Human or AI Bot actor:
//! 3:1 cover banner, left-aligned circular overlapping avatar, right-aligned action pills,
//! bold name + `BOT` badge + `@handle` + inline-editable bio + live stats (`动态 / 图文 / 获赞`),
//! X underline tabs (`动态 / 图文 / 赞过`), and full X post cards.

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::{
    EditorialFeedDisplayMode, render_editorial_controls_panel,
};
use super::moments_composer::render_moments_composer;
use super::moments_header::{
    XUnderlineTabItem, render_x_identity_switcher_if_open, render_x_profile_header,
    render_x_underline_tabs_bar,
};
use super::moments_state::MomentsProfileTab;
use super::moments_view::render_moment_feed_card;
use super::workspace::CommunityWorkspace;

/// Renders the X/Twitter Profile Home Page for `actor_id` (`MomentsSubView::ProfileAlbum`).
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
    let moments = &ws.state.moments;
    let ed = &ws.state.editorial;
    let now_ms = chrono::Utc::now().timestamp_millis();

    let active_identity = moments.active_identity(is_zh);
    let profile_actor = moments.resolve_actor(actor_id, is_zh);
    let is_own_profile = profile_actor.actor_id == active_identity.actor_id;
    let is_controlled_bot =
        profile_actor.is_bot() && moments.is_controlled_actor(&profile_actor.actor_id);
    let active_tab = moments.profile_tab;

    let visible_posts = moments.filter_profile_posts(actor_id, active_tab);

    let tabs = vec![
        XUnderlineTabItem {
            id: SharedString::from("moments-x-profile-tab-posts"),
            label: tr_str(lang, "动态", "Posts").to_string(),
            active: active_tab == MomentsProfileTab::Posts,
            on_select: Box::new(|this, cx| {
                this.set_moment_profile_tab(MomentsProfileTab::Posts, cx);
            }),
        },
        XUnderlineTabItem {
            id: SharedString::from("moments-x-profile-tab-media"),
            label: tr_str(lang, "图文", "Media").to_string(),
            active: active_tab == MomentsProfileTab::Media,
            on_select: Box::new(|this, cx| {
                this.set_moment_profile_tab(MomentsProfileTab::Media, cx);
            }),
        },
        XUnderlineTabItem {
            id: SharedString::from("moments-x-profile-tab-likes"),
            label: tr_str(lang, "赞过", "Likes").to_string(),
            active: active_tab == MomentsProfileTab::Likes,
            on_select: Box::new(|this, cx| {
                this.set_moment_profile_tab(MomentsProfileTab::Likes, cx);
            }),
        },
    ];

    let mut page = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas());

    if let Some(switcher) = render_x_identity_switcher_if_open(ws, mode, cx) {
        page = page.child(switcher);
    }

    page = page
        .child(render_x_profile_header(ws, &profile_actor, mode, true, cx))
        .child(render_x_underline_tabs_bar(tabs, &pal, cx));

    if ed.controls_open {
        page = page.child(
            div()
                .w_full()
                .px(px(14.0))
                .pt(px(10.0))
                .child(render_editorial_controls_panel(ws, mode, cx)),
        );
    }

    if moments.composer_open {
        page = page.child(render_moments_composer(ws, mode, false, cx));
    }

    if visible_posts.is_empty() {
        page = page.child(render_x_profile_empty_state(
            active_tab,
            is_own_profile,
            is_controlled_bot,
            profile_actor.bot_id,
            profile_actor.chat_id,
            profile_actor.display_name,
            &pal,
            lang,
            cx,
        ));
    } else {
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
        for (idx, post) in visible_posts.into_iter().enumerate() {
            list = list.child(render_moment_feed_card(
                ws, post, idx, mode, now_ms, is_zh, "profile", cx,
            ));
        }
        page = page.child(list);
    }

    page.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_x_profile_empty_state(
    tab: MomentsProfileTab,
    is_own_profile: bool,
    is_controlled_bot: bool,
    bot_id: Option<i64>,
    chat_id: Option<u64>,
    actor_name: String,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let (icon, title, subtitle) = match tab {
        MomentsProfileTab::Posts => (
            IconName::ComposePen,
            tr_str(lang, "还没有发布过动态", "No posts yet"),
            if is_own_profile {
                tr_str(
                    lang,
                    "点击上方「发动态」即可发布第一条图文或工作经验动态。",
                    "Tap Post above to share your first update or milestone.",
                )
            } else {
                tr_str(
                    lang,
                    "TA 发布的动态将会展示在这个 X 风格主页时间线里。",
                    "Posts shared by this account will appear here.",
                )
            },
        ),
        MomentsProfileTab::Media => (
            IconName::Camera,
            tr_str(lang, "暂无图文动态", "No media posts yet"),
            tr_str(
                lang,
                "带有 1–9 张图片的动态会自动归档在「图文」标签页下。",
                "Posts containing photos will show up under Media.",
            ),
        ),
        MomentsProfileTab::Likes => (
            IconName::HeartReaction,
            tr_str(lang, "还没有赞过的动态", "No liked posts yet"),
            tr_str(
                lang,
                "点亮红心赞过的动态会集中显示在这里。",
                "Posts liked with a heart will appear here.",
            ),
        ),
    };

    div()
        .w_full()
        .py(px(44.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(9.0))
        .child(tg_icon_rgba(icon, 26.0, ob.text_dim()))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(
            div()
                .max_w(px(320.0))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.5))
                .text_color(ob.text_muted())
                .child(subtitle),
        )
        .when(tab == MomentsProfileTab::Posts && (is_own_profile || is_controlled_bot), |col| {
            col.child(
                div()
                    .pt(px(6.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .when(is_own_profile, |row| {
                        row.child(
                            div()
                                .id("moments-x-profile-empty-compose-btn")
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
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_moment_composer(cx);
                                    }),
                                )
                                .child(tr_str(lang, "发布第一条动态", "Post First Update")),
                        )
                    })
                    .when(is_controlled_bot, |row| {
                        let name_for_bot = actor_name.clone();
                        row.child(
                            div()
                                .id("moments-x-profile-empty-ask-bot-btn")
                                .cursor_pointer()
                                .px(px(13.0))
                                .py(px(6.5))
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
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(bid) = bot_id {
                                            this.ask_specific_bot_publish_moment(
                                                bid,
                                                chat_id,
                                                name_for_bot.clone(),
                                                cx,
                                            );
                                        } else {
                                            this.ask_active_bot_publish_moment(cx);
                                        }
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
                                    "Ask Bot to Post",
                                )),
                        )
                    }),
            )
        })
        .into_any_element()
}
