//! Apple Music macOS section (`MusicHubView`): Home, New, Radio, Library, My Music,
//! Top Charts tracklist, square 1:1 album grid, Album Detail with Tracklist & Synced Lyrics,
//! and instant playback wired to `MusicTransportEngine` + `MusicPlayerBar`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_media::media::audio::MusicPlaybackState;
use gpui_telegram_proto::creations::{
    CatalogSortMode, CreationKind, CreationPayload, CreationReviewStatus, MusicPayload,
    PublicCatalogItemDto, UpsertCreationStateRequest, UserCreationDto,
};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, apple_shelf_header, cover_artwork_box, empty_state_card_shell,
    filter_pill, format_duration_ms, format_duration_secs, hero_banner,
    openbot_marketplace_nav_item, openbot_marketplace_shell, openbot_page_header,
    openbot_primary_cta_btn, openbot_secondary_btn, rating_pill, render_editable_field_box,
    review_status_badge, OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH,
};
use crate::views::content_hub::music_player_bar::MUSIC_ACCENT;
use crate::views::content_hub::{
    render_community_reviews_panel, ContentHubEvent, ContentHubInputTarget, ContentHubSection,
    ContentHubWorkspace,
};

/// Canonical Apple Music sub-navigation tabs.
pub const MUSIC_SUB_TABS: &[(&str, &str, &str)] = &[
    ("home", "主页", "Home"),
    ("new", "发现", "New"),
    ("radio", "电台", "Radio"),
    ("library", "资料库", "Library"),
];

pub fn normalize_music_sub_tab(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "home" | "listen_now" | "for_you" | "my_music" | "my_creations" | "mine" => "home",
        "new" | "browse" | "discover" | "charts" => "new",
        "radio" => "radio",
        "library" | "loved" | "saved" => "library",
        _ => "home",
    }
}

fn extract_music_payload(creation: &UserCreationDto) -> MusicPayload {
    match &creation.payload {
        CreationPayload::Music(mp) => mp.clone(),
        _ => MusicPayload {
            artist: creation.author_display_name.clone(),
            album_title: creation.title.clone(),
            release_year: 2026,
            primary_genre: creation
                .genres
                .first()
                .cloned()
                .unwrap_or_else(|| "Electronic".to_string()),
            mood_tags: Vec::new(),
            bpm: 112,
            musical_key: "C Major".to_string(),
            time_signature: "4/4".to_string(),
            total_duration_secs: 60,
            tracks: Vec::new(),
        },
    }
}

fn catalog_item_to_music_creation(item: &PublicCatalogItemDto) -> UserCreationDto {
    let payload = item.payload.clone().unwrap_or_else(|| {
        CreationPayload::Music(MusicPayload {
            artist: item.author_display_name.clone(),
            album_title: item.title.clone(),
            release_year: 2026,
            primary_genre: item
                .genres
                .first()
                .cloned()
                .unwrap_or_else(|| "Electronic".to_string()),
            mood_tags: item.tags.clone(),
            bpm: 115,
            musical_key: "C Major".to_string(),
            time_signature: "4/4".to_string(),
            total_duration_secs: 45,
            tracks: Vec::new(),
        })
    });
    UserCreationDto {
        creation_id: item.creation_id.clone(),
        owner_user_id: item.owner_user_id,
        creator_bot_user_id: None,
        creator_chat_id: None,
        kind: CreationKind::Music,
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        summary: item.summary.clone(),
        author_display_name: item.author_display_name.clone(),
        language: item.language.clone(),
        genres: item.genres.clone(),
        tags: item.tags.clone(),
        cover: item.cover.clone(),
        age_rating: item.age_rating.clone(),
        payload,
        version: item.published_version,
        cloud_revision: 0,
        review_status: CreationReviewStatus::Published,
        visibility: gpui_telegram_proto::creations::CreationVisibility::Public,
        has_live_published_version: true,
        published_version: Some(item.published_version),
        rejection_reason: None,
        review_notes: None,
        submitted_at_ms: None,
        reviewed_at_ms: None,
        published_at_ms: Some(item.published_at_ms),
        created_at_ms: item.published_at_ms,
        updated_at_ms: item.updated_at_ms,
        deleted_at_ms: None,
        rating_avg: item.rating_avg,
        rating_count: item.rating_count,
        engagement_count: item.engagement_count,
        save_or_install_count: item.save_or_install_count,
    }
}

fn render_square_album_card(
    item: &PublicCatalogItemDto,
    is_now_playing: bool,
    is_loved: bool,
    pal: TdesktopThemePalette,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let card_hover = ob.bg_control_hover();
    let cid = item.creation_id.clone();
    let item_clone = item.clone();
    let item_play = item.clone();
    div()
        .id(SharedString::from(format!("music-album-card-{cid}")))
        .cursor_pointer()
        .w(px(168.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .hover(move |s| s.bg(card_hover))
        .border_1()
        .border_color(if is_now_playing {
            ob.border_strong_hairline()
        } else {
            ob.frame_card_border()
        })
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.selected_creation_id = Some(cid.clone());
                this.selected_catalog_item = Some(item_clone.clone());
                if this
                    .selected_detail_creation
                    .as_ref()
                    .is_some_and(|d| d.creation_id != cid)
                {
                    this.selected_detail_creation = this.find_my_creation(&cid).cloned();
                }
                cx.emit(ContentHubEvent::OpenCreationDetail {
                    section: ContentHubSection::Music,
                    creation_id: cid.clone(),
                    action: Some("open".to_string()),
                });
                cx.notify();
            }),
        )
        // 1:1 album square with OpenBot monochrome floating quick-play button
        .child(
            div()
                .relative()
                .w(px(148.0))
                .h(px(148.0))
                .child(cover_artwork_box(&item.cover, 148.0, 148.0, 10.0, 0x4E3840))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "music-album-quickplay-{}",
                            item.creation_id
                        )))
                        .cursor_pointer()
                        .absolute()
                        .bottom(px(8.0))
                        .right(px(8.0))
                        .w(px(32.0))
                        .h(px(32.0))
                        .rounded(px(999.0))
                        .bg(ob.surface_light())
                        .hover(|s| s.opacity(0.84))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_on_light())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ContentHubEvent::PlayMusicCreation {
                                    creation: catalog_item_to_music_creation(&item_play),
                                    track_index: 0,
                                    shuffle: false,
                                });
                            }),
                        )
                        .child(if is_now_playing { "♫" } else { "▶" }),
                )
                .when(is_loved, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(7.0))
                            .left(px(7.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.62))
                            .text_size(px(10.0))
                            .text_color(rgb(0xFFFFFF))
                            .child("♥"),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .truncate()
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(item.author_display_name.clone()),
                )
                .child(
                    div()
                        .pt(px(2.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(rating_pill(item.rating_avg, item.rating_count, pal)),
                ),
        )
}

fn render_music_album_detail(
    ws: &mut ContentHubWorkspace,
    detail: UserCreationDto,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let payload = extract_music_payload(&detail);
    let cid = detail.creation_id.clone();
    let saved_state = ws.my_creation_states.get(&cid).cloned();
    let in_library = saved_state.as_ref().is_some_and(|s| s.in_library);
    let is_loved = saved_state.as_ref().is_some_and(|s| s.favorite);
    let is_own = ws.find_my_creation(&cid).is_some();
    let is_published = detail.review_status == CreationReviewStatus::Published;

    let current_playing_track_id = ws
        .music_engine
        .current_track()
        .filter(|t| t.creation_id.as_deref() == Some(cid.as_str()))
        .map(|t| t.track_id.clone());
    let is_playing_now = ws.music_engine.state() == MusicPlaybackState::Playing;
    let active_lyric_idx = ws.music_engine.active_lyric_index();

    let detail_play = detail.clone();
    let detail_shuffle = detail.clone();
    let cid_lib = cid.clone();
    let cid_love = cid.clone();

    let artist = if payload.artist.trim().is_empty() {
        detail.author_display_name.clone()
    } else {
        payload.artist.clone()
    };

    let displayed_lyrics = ws
        .music_engine
        .current_track()
        .filter(|t| t.creation_id.as_deref() == Some(cid.as_str()))
        .map(|t| t.lyrics.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| {
            payload.tracks.first().map(|tr| {
                tr.lyrics
                    .iter()
                    .map(|l| gpui_telegram_media::media::audio::SynthLyricLine {
                        timestamp_ms: l.timestamp_ms,
                        text: l.text.clone(),
                    })
                    .collect()
            })
        })
        .unwrap_or_default();

    div()
        .id("apple-music-detail-panel")
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    openbot_secondary_btn(
                        "music-detail-back-btn",
                        tr_str(&lang, "← 返回音乐", "← Back to Music"),
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    ),
                )
                .when(is_own, |el| {
                    el.child(review_status_badge(detail.review_status, &lang, pal))
                }),
        )
        // Album Header
        .child(
            apple_grouped_card(pal)
                .p(px(20.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(20.0))
                .child(cover_artwork_box(&detail.cover, 160.0, 160.0, 12.0, 0x4E3840))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(250.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(detail.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(artist),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(rating_pill(detail.rating_avg, detail.rating_count, pal))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(format!(
                                            "{} · {} BPM · {} · {} {} · {}",
                                            payload.primary_genre,
                                            payload.bpm,
                                            payload.musical_key,
                                            payload.tracks.len().max(1),
                                            tr_str(&lang, "首", "tracks"),
                                            format_duration_secs(u64::from(
                                                payload.total_duration_secs.max(1)
                                            ))
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_secondary())
                                .child(detail.summary.clone()),
                        )
                        .child(
                            div()
                                .pt(px(8.0))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    openbot_primary_cta_btn(
                                        "music-detail-play-btn",
                                        tr_str(&lang, "▶ 播放", "▶ Play"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::PlayMusicCreation {
                                                creation: detail_play.clone(),
                                                track_index: 0,
                                                shuffle: false,
                                            });
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "music-detail-shuffle-btn",
                                        tr_str(&lang, "⇄ 随机播放", "⇄ Shuffle"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::PlayMusicCreation {
                                                creation: detail_shuffle.clone(),
                                                track_index: 0,
                                                shuffle: true,
                                            });
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "music-detail-library-btn",
                                        if in_library {
                                            tr_str(&lang, "✓ 已在资料库", "✓ In Library")
                                        } else {
                                            tr_str(&lang, "+ 资料库", "+ Add")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: cid_lib.clone(),
                                                req: UpsertCreationStateRequest {
                                                    in_library: Some(!in_library),
                                                    ..Default::default()
                                                },
                                            });
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "music-detail-love-btn",
                                        if is_loved {
                                            tr_str(&lang, "♥ 已喜爱", "♥ Loved")
                                        } else {
                                            tr_str(&lang, "♡ 喜爱", "♡ Love")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: cid_love.clone(),
                                                req: UpsertCreationStateRequest {
                                                    favorite: Some(!is_loved),
                                                    ..Default::default()
                                                },
                                            });
                                        }),
                                    ),
                                ),
                        ),
                ),
        )
        // Tracklist Table
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(apple_shelf_header(
                    tr_str(&lang, "曲目列表", "Tracks"),
                    Some(format!(
                        "{} {}",
                        payload.tracks.len().max(1),
                        tr_str(&lang, "首", "songs")
                    )),
                    pal,
                ))
                .children(payload.tracks.iter().enumerate().map(|(idx, tr)| {
                    let is_active =
                        current_playing_track_id.as_deref() == Some(tr.track_id.as_str());
                    let detail_row = detail.clone();
                    let hover_bg = ob.bg_control_hover();
                    div()
                        .id(SharedString::from(format!("music-track-row-{idx}")))
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(9.0))
                        .rounded(px(8.0))
                        .bg(if is_active {
                            ob.bg_control_active()
                        } else {
                            rgba(0x00000000)
                        })
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.emit(ContentHubEvent::PlayMusicCreation {
                                    creation: detail_row.clone(),
                                    track_index: idx,
                                    shuffle: false,
                                });
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .w(px(22.0))
                                        .flex_shrink_0()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_active {
                                            ob.text_primary()
                                        } else {
                                            ob.text_muted()
                                        })
                                        .child(if is_active && is_playing_now {
                                            "♫".to_string()
                                        } else {
                                            format!("{}", tr.track_number.max((idx + 1) as u32))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(if is_active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(ob.text_primary())
                                                .child(tr.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(format!(
                                                    "{} BPM · {} · {} notes",
                                                    tr.bpm,
                                                    tr.musical_key,
                                                    tr.melody_notes.len()
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(format_duration_secs(u64::from(tr.duration_secs))),
                        )
                })),
        )
        // Inline Synced Lyrics card
        .when(!displayed_lyrics.is_empty(), |el| {
            el.child(
                apple_grouped_card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(apple_shelf_header(
                        tr_str(&lang, "同步歌词", "Synced Lyrics"),
                        Some(format!(
                            "{} {}",
                            displayed_lyrics.len(),
                            tr_str(&lang, "句", "lines")
                        )),
                        pal,
                    ))
                    .children(displayed_lyrics.iter().enumerate().map(|(idx, line)| {
                        let is_cur = current_playing_track_id.is_some()
                            && active_lyric_idx == Some(idx);
                        let ts_ms = u64::from(line.timestamp_ms);
                        let hover_bg = ob.bg_control_hover();
                        div()
                            .id(SharedString::from(format!("music-detail-lyric-{idx}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(if is_cur {
                                ob.bg_control_active()
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let _ = this.music_engine.seek_ms(ts_ms);
                                    cx.emit(ContentHubEvent::MusicTransportChanged);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(38.0))
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(format_duration_ms(ts_ms)),
                            )
                            .child(
                                div()
                                    .text_size(px(if is_cur { 14.0 } else { 12.5 }))
                                    .font_weight(if is_cur {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_cur {
                                        ob.text_primary()
                                    } else {
                                        ob.text_secondary()
                                    })
                                    .child(line.text.clone()),
                            )
                    })),
            )
        })
        // Community Ratings & Reviews
        .child(render_community_reviews_panel(
            ws,
            &cid,
            is_published,
            MUSIC_ACCENT,
            cx,
        ))
        .into_any_element()
}

pub fn render_music_hub_view(
    ws: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("fabushi-music-hub")
        .flex_1()
        .p(px(20.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 音乐", "Fabushi Music")),
        )
        .into_any_element()
}
