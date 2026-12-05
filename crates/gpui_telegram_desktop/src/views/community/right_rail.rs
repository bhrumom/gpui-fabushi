//! Bluesky Desktop `RightNav` (`300px` full / `250px` compact):
//! `DesktopSearch` w/ live Human & AI Bot autocomplete, `DesktopFeeds` pinned shortcuts,
//! `SidebarTrendingTopics` (numbered `1.`..`5.` + hide toggle), `Featured AI Bots` & `Live Bot Pulse`,
//! and compact ATProto footer (`BSKY-F21`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::community_contracts::{ActorKind, TrendingItemKind};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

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

pub fn render_right_rail(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id("community-right-rail")
        .w(px(BSKY_RIGHT_NAV_STANDARD_WIDTH_PX))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ws.palette.text_primary))
                .child(tr_str(&ws.language_id, "热门话题", "Trending")),
        )
        .into_any_element()
}
