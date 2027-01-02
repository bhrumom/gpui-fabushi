//! Integrated Music (`音乐`) tab inside Fabushi Moments (`动态`).
//!
//! Matches the minimalist WeChat Channels music showcase aesthetic:
//! - Clean accent top action bar (`发表音乐`, `作品管理` filter, `刷新`)
//! - Inline `发表音乐` publish drawer with full English + CJK IME inputs
//! - `热门` track rows with 52×52 rounded cover art, active equalizer overlay,
//!   `{artist}  {MM:SS}  ▷ {play_count}` metadata, and Global Floating Dock activation
//! - `专辑` responsive 2/3-column square cover card grid with release year & play count.

use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::TdesktopThemePalette;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_header::{
    render_moments_action_bar, render_moments_action_link, render_moments_cover_box,
    render_moments_form_actions, render_moments_form_header, render_moments_multiline_field,
    render_moments_refresh_chip, render_moments_single_line_field,
};
use super::moments_state::{
    MomentsMusicAlbumItem, MomentsMusicTrackItem, MomentsWorksFilter, format_duration_mm_ss,
    format_moments_play_count,
};
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

const COLLAPSED_TRACKS_LIMIT: usize = 5;
const COLLAPSED_ALBUMS_DOCKED: usize = 4;
const COLLAPSED_ALBUMS_WIDE: usize = 6;

/// Renders the integrated Moments `音乐` tab body directly below the underline tabs bar.
pub(super) fn render_moments_music_tab(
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
    let filtered_tracks: Vec<&MomentsMusicTrackItem> = moments.visible_music_tracks(is_zh);
    let filtered_albums: Vec<&MomentsMusicAlbumItem> = moments.visible_music_albums(is_zh);

    let mut root = div()
        .id("moments-music-tab-root")
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas())
        .child(render_music_action_row(
            moments.music_publish_open,
            moments.music_filter,
            scoped_actor.is_some(),
            can_author,
            side_pad,
            &pal,
            lang,
            cx,
        ));

    if can_author && moments.music_publish_open {
        root = root.child(render_music_publish_form(ws, mode, side_pad, cx));
    }

    if filtered_tracks.is_empty() && filtered_albums.is_empty() {
        return root
            .child(render_music_empty_state(
                moments.music_filter == MomentsWorksFilter::Mine,
                scoped_actor.as_ref().map(|a| a.display_name.as_str()),
                can_author,
                &pal,
                lang,
                cx,
            ))
            .into_any_element();
    }

    if !filtered_tracks.is_empty() {
        let total = filtered_tracks.len();
        let has_more = total > COLLAPSED_TRACKS_LIMIT;
        let visible = if moments.music_tracks_expanded {
            &filtered_tracks[..]
        } else {
            &filtered_tracks[..total.min(COLLAPSED_TRACKS_LIMIT)]
        };

        let mut hot_section = div()
            .w_full()
            .min_w(px(0.0))
            .pt(px(14.0))
            .flex()
            .flex_col()
            .child(render_music_section_header(
                "moments-music-hot-toggle",
                tr_str(lang, "热门", "Popular"),
                has_more,
                moments.music_tracks_expanded,
                side_pad,
                &pal,
                lang,
                Box::new(|this, cx| {
                    this.state.moments.music_tracks_expanded =
                        !this.state.moments.music_tracks_expanded;
                    cx.notify();
                }),
                cx,
            ));

        for (idx, track) in visible.iter().copied().enumerate() {
            let is_active = moments.is_music_track_active(track);
            hot_section = hot_section.child(render_music_track_row(
                track,
                idx,
                is_active,
                is_active && moments.is_music_playing,
                &ws.media_base_url,
                side_pad,
                &pal,
                lang,
                is_zh,
                cx,
            ));
        }
        root = root.child(hot_section);
    }

    if !filtered_albums.is_empty() {
        let cap = if docked {
            COLLAPSED_ALBUMS_DOCKED
        } else {
            COLLAPSED_ALBUMS_WIDE
        };
        let total = filtered_albums.len();
        let has_more = total > cap;
        let visible = if moments.music_albums_expanded {
            &filtered_albums[..]
        } else {
            &filtered_albums[..total.min(cap)]
        };

        let mut grid = div()
            .w_full()
            .min_w(px(0.0))
            .px(px(side_pad))
            .pt(px(8.0))
            .pb(px(16.0))
            .grid()
            .grid_cols(if docked { 2 } else { 3 })
            .gap(px(12.0));

        for (idx, album) in visible.iter().copied().enumerate() {
            let is_playing_album = moments.is_music_playing
                && moments.active_music_creation_id.as_deref() == Some(album.creation_id.as_str());
            grid = grid.child(render_music_album_card(
                album,
                idx,
                is_playing_album,
                &ws.media_base_url,
                docked,
                &pal,
                is_zh,
                cx,
            ));
        }

        root = root.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(16.0))
                .flex()
                .flex_col()
                .child(render_music_section_header(
                    "moments-music-albums-toggle",
                    tr_str(lang, "专辑", "Albums"),
                    has_more,
                    moments.music_albums_expanded,
                    side_pad,
                    &pal,
                    lang,
                    Box::new(|this, cx| {
                        this.state.moments.music_albums_expanded =
                            !this.state.moments.music_albums_expanded;
                        cx.notify();
                    }),
                    cx,
                ))
                .child(grid),
        );
    }

    root.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_music_action_row(
    publish_open: bool,
    filter: MomentsWorksFilter,
    is_actor_scoped: bool,
    can_author: bool,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let is_mine = filter == MomentsWorksFilter::Mine;
    let mut actions = Vec::new();
    if can_author {
        actions.push(render_moments_action_link(
            "moments-music-publish-toggle",
            tr_str(lang, "发表音乐", "Publish Music"),
            publish_open,
            false,
            pal,
            Box::new(|this, cx| this.toggle_moments_music_publish_form(cx)),
            cx,
        ));
    }
    if !is_actor_scoped {
        actions.push(render_moments_action_link(
            "moments-music-manage-filter",
            if is_mine {
                tr_str(lang, "全部作品", "All Tracks")
            } else {
                tr_str(lang, "作品管理", "My Tracks")
            },
            is_mine,
            is_mine,
            pal,
            Box::new(|this, cx| {
                this.state.moments.music_filter = match this.state.moments.music_filter {
                    MomentsWorksFilter::All => MomentsWorksFilter::Mine,
                    MomentsWorksFilter::Mine => MomentsWorksFilter::All,
                };
                cx.notify();
            }),
            cx,
        ));
    }
    render_moments_action_bar(
        actions,
        render_moments_refresh_chip(
            "moments-music-refresh-btn",
            CommunityWorkspaceAction::RefreshMomentsMusic,
            false,
            pal,
            lang,
            cx,
        ),
        side_pad,
        pal,
    )
}

fn render_music_publish_form(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    side_pad: f32,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let draft = &ws.state.moments.music_publish_draft;
    let can_submit = !draft.submitting && !draft.title.trim().is_empty();

    div()
        .id("moments-music-publish-form")
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_surface())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(render_moments_form_header(
            "moments-music-form-close",
            tr_str(lang, "发表音乐作品", "Publish Music Track"),
            None,
            &pal,
            Box::new(|this, cx| this.close_moments_music_publish_form(cx)),
            cx,
        ))
        .child(render_moments_single_line_field(
            "moments-music-title-input",
            tr_str(lang, "歌曲名称 *", "Track Title *"),
            &draft.title,
            tr_str(lang, "例如：晴天里的微风", "e.g. Midnight Breeze"),
            ActiveCommunityInput::MomentMusicTitle,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .when(docked, |el| el.flex_col())
                .gap(px(8.0))
                .child(render_moments_single_line_field(
                    "moments-music-artist-input",
                    tr_str(lang, "歌手 / 音乐人", "Artist"),
                    &draft.artist,
                    tr_str(lang, "默认使用当前身份", "Defaults to active identity"),
                    ActiveCommunityInput::MomentMusicArtist,
                    draft.submitting,
                    ws,
                    mode,
                    cx,
                ))
                .child(render_moments_single_line_field(
                    "moments-music-album-input",
                    tr_str(lang, "所属专辑", "Album"),
                    &draft.album_title,
                    tr_str(lang, "单曲可留空", "Optional for singles"),
                    ActiveCommunityInput::MomentMusicAlbum,
                    draft.submitting,
                    ws,
                    mode,
                    cx,
                )),
        )
        .child(render_moments_single_line_field(
            "moments-music-genre-input",
            tr_str(lang, "曲风 / 流派", "Genre"),
            &draft.genre,
            tr_str(
                lang,
                "流行 / 轻音乐 / 民谣 / 电子",
                "Pop / Lo-Fi / Indie / Ambient",
            ),
            ActiveCommunityInput::MomentMusicGenre,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(render_moments_multiline_field(
            "moments-music-lyrics-input",
            tr_str(lang, "歌词 / 旋律风格（可选）", "Lyrics / Style (Optional)"),
            &draft.lyrics_or_style,
            tr_str(
                lang,
                "输入歌词片段或编曲风格，系统将自动合成可播放音频…",
                "Enter lyrics or mood cues; playable audio is synthesized automatically…",
            ),
            62.0,
            ActiveCommunityInput::MomentMusicLyrics,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "发布范围", "Visibility")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-music-vis-public",
                                    tr_str(
                                        lang,
                                        "公开（官方 AI 审核通过即上架）",
                                        "Public (Official AI Auto-Publish)",
                                    ),
                                    draft.visibility.is_public(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.music_publish_draft.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Public;
                                        cx.notify();
                                    }),
                                    cx,
                                ))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-music-vis-private",
                                    tr_str(
                                        lang,
                                        "仅自己可见（免审核）",
                                        "Private · Only Me (No Review)",
                                    ),
                                    draft.visibility.is_private(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.music_publish_draft.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Private;
                                        cx.notify();
                                    }),
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .child(if draft.visibility.is_private() {
                            tr_str(
                                lang,
                                "仅自己可见：免审核、零额度消耗，不会展示在公开音乐列表。",
                                "Private: no AI review required, zero quota spent, hidden from public feeds.",
                            )
                        } else {
                            tr_str(
                                lang,
                                "公开发布由 Fabushi 官方订阅模型 AI 审核，通过即自动上架（不支持本地/免费模型）。",
                                "Public publishing is audited by Fabushi official subscription models and auto-published upon pass.",
                            )
                        }),
                ),
        )
        .when_some(draft.error.clone(), |col, err| {
            col.child(div().text_size(px(11.5)).text_color(ob.danger()).child(err))
        })
        .child(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .justify_end()
                .child(render_moments_form_actions(
                    "moments-music-form-cancel",
                    "moments-music-form-submit",
                    if draft.submitting {
                        if draft.visibility.is_private() {
                            tr_str(lang, "私密保存中…", "Saving…")
                        } else {
                            tr_str(lang, "官方 AI 审核中…", "AI Reviewing…")
                        }
                    } else if draft.visibility.is_private() {
                        tr_str(lang, "私密发表（免审核）", "Publish Privately")
                    } else {
                        tr_str(lang, "立即发表", "Publish")
                    },
                    can_submit,
                    &pal,
                    lang,
                    Box::new(|this, cx| this.close_moments_music_publish_form(cx)),
                    Box::new(|this, cx| this.submit_moments_music_publish(cx)),
                    cx,
                )),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_music_section_header(
    toggle_id: &'static str,
    title: &'static str,
    has_more: bool,
    expanded: bool,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    on_toggle: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .pb(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .when(has_more, |row| {
            row.child(
                div()
                    .id(toggle_id)
                    .cursor_pointer()
                    .px(px(4.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(ob.hover()))
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_toggle(this, cx);
                        }),
                    )
                    .child(if expanded {
                        tr_str(lang, "收起", "Less")
                    } else {
                        tr_str(lang, "全部 ›", "All ›")
                    }),
            )
        })
        .into_any_element()
}

fn render_music_equalizer_overlay(is_playing: bool) -> AnyElement {
    let mut ov = div()
        .absolute()
        .inset_0()
        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.45))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(3.0));
    if is_playing {
        for (h, color) in [(10.0, 0xFFFFFFu32), (17.0, 0x22C55E), (12.0, 0xFFFFFF)] {
            ov = ov.child(div().w(px(3.0)).h(px(h)).rounded_full().bg(rgb(color)));
        }
    } else {
        ov = ov.child(openbot_stage_icon(
            OpenBotStageIcon::Play,
            18.0,
            rgb(0xFFFFFF),
        ));
    }
    ov.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_music_track_row(
    track: &MomentsMusicTrackItem,
    idx: usize,
    is_active: bool,
    is_playing: bool,
    media_base_url: &str,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let subtitle = format!(
        "{}   {}   ▷ {}",
        track.artist,
        format_duration_mm_ss(track.duration_secs),
        format_moments_play_count(track.play_count, is_zh),
    );
    let cid_row = track.creation_id.clone();
    let tid_row = track.track_id.clone();
    let cid_open = track.creation_id.clone();
    let tid_open = track.track_id.clone();

    let cover_box = render_moments_cover_box(
        media_base_url,
        track.cover_image_url.as_deref(),
        track.cover_accent_hex,
        0x1D4ED8,
        &track.cover_emoji,
        "🎵",
        22.0,
        ob.border_hairline(),
    )
    .w(px(52.0))
    .h(px(52.0))
    .flex_shrink_0()
    .rounded(px(8.0))
    .when(is_active, |el| {
        el.child(render_music_equalizer_overlay(is_playing))
    });

    div()
        .id(SharedString::from(format!("moments-music-track-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(10.0))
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
                this.emit_action(
                    CommunityWorkspaceAction::PlayMomentsMusic {
                        creation_id: cid_row.clone(),
                        track_id: Some(tid_row.clone()),
                        open_full_view: false,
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
                .gap(px(4.0))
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
                                .font_weight(if is_active {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_active {
                                    ob.success()
                                } else {
                                    ob.text_primary()
                                })
                                .child(track.title.clone()),
                        )
                        .when_some(track.status_label.clone(), |row, st| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.0))
                                    .text_color(ob.text_muted())
                                    .child(st),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(ob.text_muted())
                        .child(subtitle),
                ),
        )
        .when(!track.is_mine, |row| {
            let cid_rep = track.creation_id.clone();
            let title_rep = track.title.clone();
            row.child(
                div()
                    .id(SharedString::from(format!("moments-music-report-{idx}")))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(3.5))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit_action(
                                CommunityWorkspaceAction::OpenContentReportModal {
                                    domain: fabushi_proto::moderation_contracts::ModerationContentDomain::Music,
                                    target_id: cid_rep.clone(),
                                    target_title: title_rep.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, "举报", "Report")),
            )
        })
        .when(is_active, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!(
                        "moments-music-open-player-{idx}"
                    )))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit_action(
                                CommunityWorkspaceAction::PlayMomentsMusic {
                                    creation_id: cid_open.clone(),
                                    track_id: Some(tid_open.clone()),
                                    open_full_view: true,
                                },
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, "播放器", "Player")),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_music_album_card(
    album: &MomentsMusicAlbumItem,
    idx: usize,
    is_playing_album: bool,
    media_base_url: &str,
    docked: bool,
    pal: &TdesktopThemePalette,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let plays = format_moments_play_count(album.play_count, is_zh);
    let year_meta = if album.release_year > 0 {
        if is_zh {
            format!("{}年  ▷ {}", album.release_year, plays)
        } else {
            format!("{} · ▷ {}", album.release_year, plays)
        }
    } else {
        format!("▷ {plays}")
    };
    let cid = album.creation_id.clone();

    div()
        .id(SharedString::from(format!("moments-music-album-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .hover(|s| s.opacity(0.90))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.emit_action(
                    CommunityWorkspaceAction::PlayMomentsMusicAlbum {
                        creation_id: cid.clone(),
                    },
                    cx,
                );
            }),
        )
        .child(
            render_moments_cover_box(
                media_base_url,
                album.cover_image_url.as_deref(),
                album.cover_accent_hex,
                0x334155,
                &album.cover_emoji,
                "💿",
                36.0,
                if is_playing_album {
                    ob.success()
                } else {
                    ob.border_hairline()
                },
            )
            .w_full()
            .h(px(if docked { 142.0 } else { 166.0 }))
            .rounded(px(10.0)),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.5))
                .line_height(px(18.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_playing_album {
                    ob.success()
                } else {
                    ob.text_primary()
                })
                .child(album.album_title.clone()),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(ob.text_muted())
                .child(year_meta),
        )
        .into_any_element()
}

fn render_music_empty_state(
    mine_only: bool,
    scoped_actor_name: Option<&str>,
    can_author: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let mut actions = Vec::new();
    if can_author {
        actions.push(super::moments_header::render_moments_pill_button(
            "moments-music-empty-publish-btn",
            tr_str(lang, "发表音乐", "Publish Music"),
            true,
            pal,
            Box::new(|this, cx| this.toggle_moments_music_publish_form(cx)),
            cx,
        ));
    }
    let title = match scoped_actor_name {
        Some(name) if !name.trim().is_empty() => {
            if is_zh {
                format!("{name} 还没有音乐作品")
            } else {
                format!("No music works from {name} yet")
            }
        }
        _ => if mine_only {
            tr_str(
                lang,
                "还没有发表过音乐作品",
                "No music tracks published yet",
            )
        } else {
            tr_str(lang, "暂无音乐作品", "No music yet")
        }
        .to_string(),
    };
    let subtitle = if scoped_actor_name.is_some() && !can_author {
        tr_str(
            lang,
            "TA 发布的音乐作品会展示在这里。",
            "Music published by this account will appear here.",
        )
    } else {
        tr_str(
            lang,
            "点击上方「发表音乐」创作你的第一首作品，也可以在聊天中让 AI Bot 为你谱曲发布。",
            "Click Publish Music above to create your first track, or ask an AI Bot to compose one.",
        )
    };
    super::moments_header::render_moments_empty_card(
        openbot_stage_icon(OpenBotStageIcon::AudioLines, 28.0, ob.text_dim()),
        title,
        subtitle,
        actions,
        pal,
    )
}
