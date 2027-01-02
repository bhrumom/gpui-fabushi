//! Integrated Games (`游戏`) tab inside Fabushi Moments (`动态`).
//!
//! Unifies Games directly with Fabushi MiniApps (`category = "game"`):
//! - Top action bar: `创作游戏小程序` (opens MiniApp Studio pre-set to `game`) and `应用商店`
//! - Clear subtitle indicating games are MiniApps (`小程序 · 游戏分类`) + source filter pills
//! - Unified list of locally installed `.fapp` games, hosted MiniApp games, store `game` MiniApps,
//!   and legacy catalog games, launching into the Global Floating Dock on click.

use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::shared_helpers::ImmersiveFeedFilter;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_header::{render_moment_actor_avatar, resolve_moment_image_source};
use super::moments_state::{
    MomentsGameItem, MomentsGameSource, MomentsGamesFilter, format_moments_play_count,
};
use super::state::CommunityWorkspaceAction;
use super::workspace::CommunityWorkspace;

/// Renders the integrated Moments `游戏` tab body directly below the underline tabs bar.
pub(super) fn render_moments_games_tab(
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
    let can_author = moments.can_author_works_in_current_view(is_zh);
    let actor_games: Vec<&MomentsGameItem> = moments.actor_scoped_games(is_zh);
    let visible_games: Vec<&MomentsGameItem> = actor_games
        .iter()
        .copied()
        .filter(|g| match moments.games_filter {
            MomentsGamesFilter::All => true,
            MomentsGamesFilter::Installed => {
                g.is_installed || g.source == MomentsGameSource::InstalledMiniApp
            }
            MomentsGamesFilter::Store => matches!(
                g.source,
                MomentsGameSource::StoreMiniApp | MomentsGameSource::HostedMiniApp
            ),
        })
        .collect();

    let mut root = div()
        .id("moments-games-tab-root")
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas());

    // 1. Clean top action row (`创作游戏小程序   沉浸刷   应用商店` + `刷新`)
    root = root.child(
        div()
            .w_full()
            .min_w(px(0.0))
            .px(px(side_pad))
            .py(px(10.0))
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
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
                        row.child(
                            div()
                                .id("moments-games-create-miniapp-btn")
                                .cursor_pointer()
                                .px(px(2.0))
                                .py(px(2.0))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent_text())
                                .hover(|s| s.opacity(0.78))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.emit_action(
                                            CommunityWorkspaceAction::CreateGameMiniApp,
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "创作游戏小程序", "Create Game MiniApp")),
                        )
                    })
                    .child(
                        div()
                            .id("moments-games-immersive-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(3.5))
                            .rounded_full()
                            .bg(ob.accent_soft())
                            .border_1()
                            .border_color(ob.accent())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.accent_text())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenImmersiveBrowse {
                                            filter: ImmersiveFeedFilter::Games,
                                            focus_item_id: None,
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(tg_icon_rgba(IconName::HubScenes, 11.5, ob.accent_text()))
                            .child(tr_str(lang, "沉浸刷", "Swipe")),
                    )
                    .child(
                        div()
                            .id("moments-games-open-store-btn")
                            .cursor_pointer()
                            .px(px(2.0))
                            .py(px(2.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.accent_text())
                            .hover(|s| s.opacity(0.78))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenMiniAppStoreGames,
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "应用商店", "MiniApp Store")),
                    ),
            )
            .child(
                div()
                    .id("moments-games-refresh-btn")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit_action(CommunityWorkspaceAction::RefreshMomentsGames, cx);
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::RotateCcw,
                        12.5,
                        ob.text_muted(),
                    ))
                    .child(tr_str(lang, "刷新", "Refresh")),
            ),
    );

    // 2. Subtle MiniApp-unified subtitle + source filter pills
    root = root.child(render_games_subtitle_and_filters(
        moments.games_filter,
        side_pad,
        &pal,
        lang,
        cx,
    ));

    // 3. Game items list or clean empty state
    if visible_games.is_empty() {
        root = root.child(render_games_empty_state(
            moments.games_filter != MomentsGamesFilter::All && !actor_games.is_empty(),
            scoped_actor.as_ref().map(|a| a.display_name.as_str()),
            can_author,
            &pal,
            lang,
            cx,
        ));
    } else {
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
        for (idx, game) in visible_games.iter().copied().enumerate() {
            let is_active = moments.is_game_active(game);
            list = list.child(render_game_row(
                game,
                idx,
                is_active,
                &ws.media_base_url,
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

fn render_games_subtitle_and_filters(
    active_filter: MomentsGamesFilter,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let filters = [
        (
            "moments-games-filter-all",
            MomentsGamesFilter::All,
            tr_str(lang, "全部", "All"),
        ),
        (
            "moments-games-filter-installed",
            MomentsGamesFilter::Installed,
            tr_str(lang, "已安装", "Installed"),
        ),
        (
            "moments-games-filter-store",
            MomentsGamesFilter::Store,
            tr_str(lang, "商店", "Store"),
        ),
    ];

    let mut pills = div().flex().items_center().gap(px(6.0));
    for (id, filter_val, label) in filters {
        let selected = active_filter == filter_val;
        pills = pills.child(
            div()
                .id(id)
                .cursor_pointer()
                .px(px(9.0))
                .py(px(3.0))
                .rounded_full()
                .bg(if selected {
                    ob.accent_soft()
                } else {
                    ob.bg_control()
                })
                .border_1()
                .border_color(if selected {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .text_size(px(11.0))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    ob.accent_text()
                } else {
                    ob.text_muted()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.moments.games_filter = filter_val;
                        cx.notify();
                    }),
                )
                .child(label),
        );
    }

    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(8.0))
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
                .gap(px(5.0))
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Puzzle,
                    12.0,
                    ob.text_muted(),
                ))
                .child(tr_str(lang, "小程序 · 游戏分类", "MiniApps · Games")),
        )
        .child(pills)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_game_row(
    game: &MomentsGameItem,
    idx: usize,
    is_active: bool,
    media_base_url: &str,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let icon_src = resolve_moment_image_source(media_base_url, game.icon_url.as_deref(), None);
    let has_icon_src = icon_src.is_some();
    let accent_hex = if game.accent_hex == 0 {
        0x4F46E5
    } else {
        game.accent_hex
    };
    let emoji = if game.icon_emoji.trim().is_empty() {
        "🎮"
    } else {
        game.icon_emoji.as_str()
    };

    let source_badge = match game.source {
        MomentsGameSource::InstalledMiniApp => tr_str(lang, "已安装", "Installed"),
        MomentsGameSource::HostedMiniApp => tr_str(lang, "小程序 · 游戏", "MiniApp"),
        MomentsGameSource::StoreMiniApp => tr_str(lang, "商店", "Store"),
        MomentsGameSource::LegacyCatalogGame => tr_str(lang, "经典游戏", "Arcade"),
    };

    let meta_line = if game.play_count > 0 {
        format!(
            "{} · ▷ {}",
            game.developer,
            format_moments_play_count(game.play_count, is_zh)
        )
    } else {
        game.developer.clone()
    };

    let launch_row_action = CommunityWorkspaceAction::LaunchMomentsGame {
        game_id: game.id.clone(),
        title: game.title.clone(),
        source: game.source,
        app_id: game.app_id.clone(),
        creation_id: game.creation_id.clone(),
        launch_url: game.launch_url.clone(),
        local_path: game.local_path.clone(),
        open_full_view: is_active,
    };
    let launch_btn_action = launch_row_action.clone();

    let icon_box = div()
        .w(px(52.0))
        .h(px(52.0))
        .flex_shrink_0()
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(rgb(accent_hex))
        .border_1()
        .border_color(if is_active {
            ob.success()
        } else {
            ob.border_hairline()
        })
        .flex()
        .items_center()
        .justify_center()
        .when_some(icon_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!has_icon_src, |el| {
            el.child(div().text_size(px(24.0)).child(emoji.to_string()))
        });

    div()
        .id(SharedString::from(format!("moments-game-row-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(11.0))
        .cursor_pointer()
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(if is_active {
            ob.accent_soft()
        } else {
            ob.bg_canvas()
        })
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.emit_action(launch_row_action.clone(), cx);
            }),
        )
        .child(icon_box)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(3.5))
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
                                .text_color(if is_active {
                                    ob.success()
                                } else {
                                    ob.text_primary()
                                })
                                .child(game.title.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(source_badge),
                        )
                        .when(is_active, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(ob.success())
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(tr_str(lang, "运行中", "Live")),
                            )
                        }),
                )
                .when(!game.description.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .child(game.description.clone()),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when_some(game.bot_id.filter(|&id| id > 0), |row, bid| {
                            let bname = game
                                .bot_display_name
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .or(game.bot_username.as_deref().filter(|s| !s.trim().is_empty()))
                                .unwrap_or(game.developer.as_str())
                                .to_string();
                            let bseed = game
                                .bot_avatar_seed
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("bot-{bid}"));
                            let bot_av = render_moment_actor_avatar(
                                &format!("bot:{bid}"),
                                fabushi_harness::feed::FeedAuthorKind::Bot,
                                &bname,
                                &bseed,
                                game.bot_avatar_shape.as_deref(),
                                game.bot_avatar_color.as_deref(),
                                game.bot_avatar_url.as_deref(),
                                media_base_url,
                                16.0,
                                pal,
                            );
                            row.child(
                                div()
                                    .id(SharedString::from(format!("moments-game-bot-{idx}")))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .hover(|s| s.opacity(0.82))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.emit_action(
                                                CommunityWorkspaceAction::OpenDmWithActor {
                                                    linked_user_id: bid,
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(bot_av)
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(0.5))
                                            .rounded(px(3.5))
                                            .bg(ob.accent_soft())
                                            .text_size(px(9.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(ob.accent_text())
                                            .child("BOT"),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(meta_line),
                        ),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("moments-game-launch-btn-{idx}")))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(12.0))
                .py(px(5.5))
                .rounded_full()
                .bg(if is_active { ob.success() } else { ob.accent() })
                .hover(|s| {
                    if is_active {
                        s.opacity(0.88)
                    } else {
                        s.bg(ob.accent_hover())
                    }
                })
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.emit_action(launch_btn_action.clone(), cx);
                    }),
                )
                .child(if is_active {
                    tr_str(lang, "继续", "Resume")
                } else {
                    tr_str(lang, "开始游戏", "Play")
                }),
        )
        .into_any_element()
}

fn render_games_empty_state(
    filtered_out: bool,
    scoped_actor_name: Option<&str>,
    can_author: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let title = if filtered_out {
        tr_str(lang, "该筛选下暂无游戏", "No games match this filter").to_string()
    } else if let Some(name) = scoped_actor_name.filter(|s| !s.trim().is_empty()) {
        if is_zh {
            format!("{name} 还没有游戏作品")
        } else {
            format!("No games from {name} yet")
        }
    } else {
        tr_str(lang, "暂无游戏小程序", "No Game MiniApps yet").to_string()
    };
    let subtitle = if scoped_actor_name.is_some() && !can_author {
        tr_str(
            lang,
            "TA 发布的游戏小程序会展示在这里。",
            "Game MiniApps published by this account will appear here.",
        )
    } else {
        tr_str(
            lang,
            "游戏在 Fabushi 中统一为「小程序 · 游戏分类」。你可以直接用 HTML5 Canvas 模板创作一款游戏，或前往应用商店发现更多。",
            "Games in Fabushi are MiniApps under the Game category. Build one with the starter canvas template or browse the MiniApp Store.",
        )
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
        .child(div().text_size(px(28.0)).child("🎮"))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(
            div()
                .max_w(px(330.0))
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
                            .id("moments-games-empty-reset-filter")
                            .cursor_pointer()
                            .px(px(14.0))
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
                                    this.state.moments.games_filter = MomentsGamesFilter::All;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "查看全部", "Show All")),
                    )
                })
                .when(can_author, |row| {
                    row.child(
                        div()
                            .id("moments-games-empty-create-btn")
                            .cursor_pointer()
                            .px(px(15.0))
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
                                    this.emit_action(
                                        CommunityWorkspaceAction::CreateGameMiniApp,
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "创作游戏小程序", "Create Game MiniApp")),
                    )
                })
                .child(
                    div()
                        .id("moments-games-empty-store-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded_full()
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.emit_action(
                                    CommunityWorkspaceAction::OpenMiniAppStoreGames,
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "逛应用商店", "Browse Store")),
                ),
        )
        .into_any_element()
}
