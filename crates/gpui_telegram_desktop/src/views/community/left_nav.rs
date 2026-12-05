//! Bluesky `LeftNav` (`240px` full / `80px` minimal) & `<800px` Compact Top Nav Bar (`BSKY-F21`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::CommunityRuntimeMode;
use gpui_telegram_proto::community_contracts::{ActorKind, FeedTab};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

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
        .py(px(10.0))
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
                gpui_telegram_proto::community_contracts::VerifiedTier::None,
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

pub fn render_left_nav(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id("community-left-nav")
        .w(px(BSKY_LEFT_NAV_STANDARD_WIDTH_PX))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ws.palette.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 社区", "Fabushi Community")),
        )
        .into_any_element()
}

pub fn render_compact_top_nav(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id("community-compact-top-nav")
        .w_full()
        .h(px(44.0))
        .px(px(12.0))
        .flex()
        .items_center()
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ws.palette.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 社区", "Fabushi Community")),
        )
        .into_any_element()
}
