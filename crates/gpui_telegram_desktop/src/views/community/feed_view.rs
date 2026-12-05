//! Bluesky Home Header, Sticky Pinned Feed `TabBar`, Live Firehose Banner, Floating `LoadLatestBtn`,
//! `NoSavedFeedsOfAnyType` Recovery, `FeedShutdownMsg`, and Inline Quick-Post Stream (`BSKY-F22`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::community_contracts::{
    ActorFilter, ActorKind, AlgoPreferencesDto, AlgoPreset, FeedSort, FeedTab, TimeWindow,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::macos_popover_surface;

use super::post_card::render_post_card;
use super::shared_widgets::{
    render_bsky_butterfly_mark, render_bsky_user_avatar, render_empty_state, render_input_display,
    render_loading_skeleton, BlueskyPalette, BskyAvatarKind,
};
use super::state::{
    sanitize_unit_f64, ActiveCommunityInput, CommunityPopover, CommunityRoute, FeedDensity,
};
use super::workspace::CommunityWorkspace;

pub const BSKY_BUTTERFLY_SIZE_PX: f32 = 28.0;
pub const BSKY_TAB_BAR_WIDTH_PX: f32 = 600.0;
pub const BSKY_TAB_ACTIVE_UNDERLINE_PX: f32 = 3.0;
pub const BSKY_LOAD_LATEST_BTN_PX: f32 = 42.0;

pub fn render_feed_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let items: Vec<AnyElement> = ws
        .state
        .feed_items
        .iter()
        .take(50)
        .enumerate()
        .map(|(i, it)| super::post_card::render_post_card(ws, it, i, cx))
        .collect();
    div()
        .id("community-feed-view")
        .flex_1()
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 社区动态", "Fabushi Community Feed")),
        )
        .children(items)
        .into_any_element()
}

pub fn render_quick_post_community_picker_popover(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div().id("community-quick-picker").bg(rgb(ws.palette.menu_bg)).p(px(10.0)).into_any_element()
}

pub fn render_algo_tuner_popover(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div().id("community-algo-tuner").bg(rgb(ws.palette.menu_bg)).p(px(10.0)).into_any_element()
}
