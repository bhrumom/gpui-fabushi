//! Themed 1:1 GPUI Renderers for Media (Photo/Video), Mosaic Album, and 100-Bar Voice Cards.

use gpui::*;
use gpui::prelude::FluentBuilder;
use std::collections::HashSet;

use crate::i18n::tr_key_or;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use super::cards::models::{AlbumItem, MediaType};
use super::entities::RichEntity;
use super::entities_render::{render_rich_message_body_with_selection, RichTextAction};
use super::rich_meta::{format_file_size, resolve_image_source};
use super::selectable_text::RichTextSelectionContext;

#[derive(Debug, Clone)]
pub enum MediaCardAction {
    OpenViewer { msg_id: u64, url: String, is_video: bool, album_index: Option<usize> },
    ToggleSpoilerMedia(u64),
    ToggleVoicePlay(u64),
    CycleVoiceSpeed(u64),
    SeekVoice(u64, f32),
    ToggleAudioPlay(u64),
    CycleAudioSpeed(u64),
    SeekAudio(u64, f32),
    ToggleVideoNotePlay(u64),
    ToggleVideoNoteMute(u64),
    RichText(RichTextAction),
}

pub fn resample_waveform_100(samples: &[u8]) -> [u8; 100] {
    let mut out = [4u8; 100];
    if samples.is_empty() {
        return out;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        let src_pos = (i as f32 / 99.0) * ((samples.len().saturating_sub(1)) as f32);
        let idx0 = (src_pos.floor() as usize).min(samples.len() - 1);
        let idx1 = (idx0 + 1).min(samples.len() - 1);
        let frac = src_pos - idx0 as f32;
        let v = (samples[idx0] as f32) * (1.0 - frac) + (samples[idx1] as f32) * frac;
        *slot = v.round().clamp(0.0, 31.0) as u8;
    }
    out
}

pub const DEFAULT_MEDIA_CARD_WIDTH: f32 = 340.0;
pub const DEFAULT_ALBUM_CARD_WIDTH: f32 = 325.0;
pub const DEFAULT_ANIMATION_CARD_WIDTH: f32 = 320.0;

#[allow(clippy::too_many_arguments)]
pub fn render_media_bubble_card<V: 'static>(
    msg_id: u64,
    media_type: MediaType,
    url: &str,
    local_path: Option<&str>,
    width: u32,
    height: u32,
    duration_secs: Option<u32>,
    file_size_bytes: u64,
    caption: Option<&str>,
    is_streaming: bool,
    is_spoiler_media: bool,
    invert_caption: bool,
    max_card_width: f32,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    explicit_entities: &[RichEntity],
    palette: &TdesktopThemePalette,
    lang_id: &str,
    is_outgoing: bool,
    text_selection: Option<&RichTextSelectionContext>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_apple = palette.is_apple_style();
    let has_caption = caption.is_some_and(|c| !c.trim().is_empty());
    let aspect = if height > 0 && width > 0 { width as f32 / height as f32 } else { 1.33 };
    let render_w = DEFAULT_MEDIA_CARD_WIDTH
        .min(max_card_width.max(160.0))
        .clamp(160.0, 410.0);
    let render_h = (render_w / aspect).clamp(150.0, 320.0);
    let is_video = matches!(media_type, MediaType::Video);
    let img_src = resolve_image_source(url, local_path);
    let spoiler_revealed = !is_spoiler_media || revealed_spoilers.contains(&(msg_id, usize::MAX));
    let url_owned = url.to_string();
    let act_click = on_action.clone();

    let badge = if let Some(dur) = duration_secs {
        if is_apple {
            format!("{}:{:02}", dur / 60, dur % 60)
        } else {
            format!("{}:{:02} · {}", dur / 60, dur % 60, format_file_size(file_size_bytes))
        }
    } else {
        format!("{} · {}", match media_type {
            MediaType::Photo => "Photo",
            MediaType::Video => "Video",
        }, format_file_size(file_size_bytes))
    };
    let show_badge = !is_apple || is_video || duration_secs.is_some();

    let media_box = div()
        .id(SharedString::from(format!("media-click-{}", msg_id)))
        .relative()
        .w(px(render_w))
        .h(px(render_h))
        .when(is_apple && !has_caption, |el| el.rounded(px(18.0)))
        .when(is_apple && has_caption && !invert_caption, |el| el.rounded_tl(px(18.0)).rounded_tr(px(18.0)))
        .when(is_apple && has_caption && invert_caption, |el| el.rounded_bl(px(18.0)).rounded_br(px(18.0)))
        .when(!is_apple, |el| el.rounded(px(10.0)))
        .overflow_hidden()
        .bg(TdesktopThemePalette::rgba_with_alpha(palette.modal_bg, 0.9))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            if !spoiler_revealed {
                act_click(this, MediaCardAction::ToggleSpoilerMedia(msg_id), cx);
            } else {
                act_click(this, MediaCardAction::OpenViewer {
                    msg_id,
                    url: url_owned.clone(),
                    is_video,
                    album_index: None,
                }, cx);
            }
        }))
        .when_some(img_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!spoiler_revealed, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x0D1520, 0.92))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(tg_icon(IconName::Lock, 26.0, 0xFFFFFF))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.16))
                            .text_size(px(12.0))
                            .text_color(rgb(0xFFFFFF))
                            .child(tr_key_or(lang_id, "lng_media_spoiler_tap", "Tap to view")),
                    ),
            )
        })
        .when(spoiler_revealed && is_video, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(48.0))
                            .h(px(48.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.50))
                            .when(is_apple, |b| {
                                b.border_1().border_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.28))
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::Play, 22.0, 0xFFFFFF)),
                    ),
            )
        })
        .when(show_badge, |el| {
            el.child(
                div()
                    .absolute()
                    .when(is_apple, |b| b.bottom(px(8.0)).right(px(8.0)))
                    .when(!is_apple, |b| b.top(px(8.0)).left(px(8.0)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .child(badge),
            )
        })
        .when(is_streaming, |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .right(px(8.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(palette.accent))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child("HD STREAM"),
            )
        });

    let caption_el = caption.filter(|c| !c.trim().is_empty()).map(|cap| {
        let act_rt = on_action.clone();
        let body = render_rich_message_body_with_selection(
            msg_id,
            cap,
            explicit_entities,
            revealed_spoilers,
            expanded_quotes,
            copied_code_msg,
            palette,
            lang_id,
            is_outgoing,
            text_selection,
            cx,
            move |this, r_act, cx| act_rt(this, MediaCardAction::RichText(r_act), cx),
        );
        if is_apple {
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(13.0))
                .when(invert_caption, |d| d.pt(px(8.0)))
                .when(!invert_caption, |d| d.pb(px(2.0)))
                .child(body)
                .into_any_element()
        } else {
            div().w_full().min_w(px(0.0)).child(body).into_any_element()
        }
    });

    let mut container = div()
        .w(px(render_w))
        .min_w(px(render_w))
        .max_w(px(render_w))
        .flex()
        .flex_col()
        .gap(px(if is_apple { 8.0 } else { 6.0 }));
    if invert_caption {
        if let Some(cap_node) = caption_el {
            container = container.child(cap_node);
        }
        container = container.child(media_box);
    } else {
        container = container.child(media_box);
        if let Some(cap_node) = caption_el {
            container = container.child(cap_node);
        }
    }
    container.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_album_mosaic_card<V: 'static>(
    msg_id: u64,
    items: &[AlbumItem],
    caption: Option<&str>,
    is_spoiler_media: bool,
    invert_caption: bool,
    max_card_width: f32,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    explicit_entities: &[RichEntity],
    palette: &TdesktopThemePalette,
    lang_id: &str,
    is_outgoing: bool,
    text_selection: Option<&RichTextSelectionContext>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let album_w = DEFAULT_ALBUM_CARD_WIDTH
        .min(max_card_width.max(160.0))
        .clamp(160.0, 410.0);
    let count = items.len().min(10);
    let spoiler_revealed = !is_spoiler_media || revealed_spoilers.contains(&(msg_id, usize::MAX));
    let render_tile = |idx: usize, w: f32, h: f32, extra_count: usize| -> AnyElement {
        let item = &items[idx];
        let is_video = matches!(item.media_type, MediaType::Video);
        let url_owned = item.url.clone();
        let src = resolve_image_source(&item.url, None);
        let act = on_action.clone();
        div()
            .id(SharedString::from(format!("album-tile-{}-{}", msg_id, idx)))
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(6.0))
            .overflow_hidden()
            .bg(rgb(item.preview_color))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !spoiler_revealed {
                    act(this, MediaCardAction::ToggleSpoilerMedia(msg_id), cx);
                } else {
                    act(
                        this,
                        MediaCardAction::OpenViewer {
                            msg_id,
                            url: url_owned.clone(),
                            is_video,
                            album_index: Some(idx),
                        },
                        cx,
                    );
                }
            }))
            .when_some(src, |el, s| {
                el.child(img(s).size_full().object_fit(ObjectFit::Cover))
            })
            .when(spoiler_revealed && is_video, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(34.0))
                                .h(px(34.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::Play, 16.0, 0xFFFFFF)),
                        ),
                )
            })
            .when(extra_count > 0, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(format!("+{}", extra_count)),
                )
            })
            .into_any_element()
    };

    let build_row = |indices: &[usize], row_h: f32| -> AnyElement {
        let cols = indices.len().max(1);
        let tile_w = (album_w - 3.0 * (cols.saturating_sub(1) as f32)) / cols as f32;
        let mut row = div().flex().gap(px(3.0));
        for &idx in indices {
            row = row.child(render_tile(idx, tile_w, row_h, 0));
        }
        row.into_any_element()
    };

    let grid = match count {
        0 => div()
            .text_size(px(12.0))
            .text_color(rgb(palette.text_secondary))
            .child("[Empty Album]")
            .into_any_element(),
        1 => render_tile(0, album_w, 220.0, 0),
        2 => build_row(&[0, 1], 180.0),
        3 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(render_tile(0, album_w, 170.0, 0))
            .child(build_row(&[1, 2], 120.0))
            .into_any_element(),
        4 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1], 128.0))
            .child(build_row(&[2, 3], 128.0))
            .into_any_element(),
        5 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1], 136.0))
            .child(build_row(&[2, 3, 4], 98.0))
            .into_any_element(),
        6 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1, 2], 108.0))
            .child(build_row(&[3, 4, 5], 108.0))
            .into_any_element(),
        7 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(render_tile(0, album_w, 130.0, 0))
            .child(build_row(&[1, 2, 3], 92.0))
            .child(build_row(&[4, 5, 6], 92.0))
            .into_any_element(),
        8 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1], 118.0))
            .child(build_row(&[2, 3, 4], 92.0))
            .child(build_row(&[5, 6, 7], 92.0))
            .into_any_element(),
        9 => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1, 2], 96.0))
            .child(build_row(&[3, 4, 5], 96.0))
            .child(build_row(&[6, 7, 8], 96.0))
            .into_any_element(),
        _ => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(build_row(&[0, 1], 112.0))
            .child(build_row(&[2, 3, 4, 5], 82.0))
            .child(build_row(&[6, 7, 8, 9], 82.0))
            .into_any_element(),
    };

    let is_apple = palette.is_apple_style();
    let has_caption = caption.is_some_and(|c| !c.trim().is_empty());
    let act_spoiler = on_action.clone();
    let grid_wrapped = div()
        .relative()
        .w(px(album_w))
        .overflow_hidden()
        .when(is_apple && !has_caption, |el| el.rounded(px(18.0)))
        .when(is_apple && has_caption && !invert_caption, |el| {
            el.rounded_tl(px(18.0)).rounded_tr(px(18.0))
        })
        .when(is_apple && has_caption && invert_caption, |el| {
            el.rounded_bl(px(18.0)).rounded_br(px(18.0))
        })
        .when(!is_apple, |el| el.rounded(px(10.0)))
        .child(grid)
        .when(!spoiler_revealed, |el| {
            el.child(
                div()
                    .id(SharedString::from(format!("album-spoiler-{}", msg_id)))
                    .absolute()
                    .inset_0()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x0D1520, 0.92))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act_spoiler(this, MediaCardAction::ToggleSpoilerMedia(msg_id), cx);
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(tg_icon(IconName::Lock, 26.0, 0xFFFFFF))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.16))
                            .text_size(px(12.0))
                            .text_color(rgb(0xFFFFFF))
                            .child(tr_key_or(lang_id, "lng_media_spoiler_tap", "Tap to view")),
                    ),
            )
        })
        .into_any_element();

    let caption_el = caption.filter(|c| !c.trim().is_empty()).map(|cap| {
        let act_rt = on_action.clone();
        let body = render_rich_message_body_with_selection(
            msg_id,
            cap,
            explicit_entities,
            revealed_spoilers,
            expanded_quotes,
            copied_code_msg,
            palette,
            lang_id,
            is_outgoing,
            text_selection,
            cx,
            move |this, r_act, cx| act_rt(this, MediaCardAction::RichText(r_act), cx),
        );
        if is_apple {
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(13.0))
                .when(invert_caption, |d| d.pt(px(8.0)))
                .when(!invert_caption, |d| d.pb(px(2.0)))
                .child(body)
                .into_any_element()
        } else {
            div().w_full().min_w(px(0.0)).child(body).into_any_element()
        }
    });

    let mut col = div()
        .w(px(album_w))
        .min_w(px(album_w))
        .max_w(px(album_w))
        .flex()
        .flex_col()
        .gap(px(if is_apple { 8.0 } else { 6.0 }));
    if invert_caption {
        if let Some(cap_node) = caption_el {
            col = col.child(cap_node);
        }
        col = col.child(grid_wrapped);
    } else {
        col = col.child(grid_wrapped);
        if let Some(cap_node) = caption_el {
            col = col.child(cap_node);
        }
    }
    col.into_any_element()
}

pub fn render_voice_waveform_card<V: 'static>(
    msg_id: u64,
    duration_secs: u32,
    waveform_5bit: &[u8],
    playback_position_secs: f32,
    is_playing: bool,
    playback_speed: f32,
    transcript: Option<&str>,
    palette: &TdesktopThemePalette,
    is_outgoing: bool,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let bars = resample_waveform_100(waveform_5bit);
    let progress = if duration_secs > 0 {
        (playback_position_secs / duration_secs as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let active_bars = (progress * 100.0).round() as usize;
    let act_play = on_action.clone();
    let act_spd = on_action.clone();
    let is_apple_out = palette.is_apple_style() && is_outgoing;
    let played_fg = if is_apple_out {
        palette.msg_out_fg
    } else if is_outgoing {
        palette.active_button_fg
    } else {
        palette.accent
    };
    let unplayed_fg = if is_apple_out {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.38)
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.text_secondary, 0.42)
    };
    let sub_fg = if is_apple_out {
        palette.msg_out_secondary_fg
    } else if is_outgoing {
        palette.msg_out_date_fg
    } else {
        palette.msg_in_date_fg
    };
    let body_fg = if is_outgoing {
        palette.msg_out_fg
    } else {
        palette.text_primary
    };
    let divider_bg = if is_apple_out {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.20)
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.text_secondary, 0.18)
    };
    let play_btn_bg = if is_apple_out { 0xFFFFFF } else { palette.accent };
    let play_btn_hover = if is_apple_out { 0xE5F2FF } else { palette.accent_hover };
    let play_icon_fg = if is_apple_out { palette.accent } else { 0xFFFFFF };
    let spd_bg = if is_apple_out {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.22)
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16)
    };
    let spd_fg = if is_apple_out { palette.msg_out_fg } else { palette.accent };
    let shown_secs = if is_playing || playback_position_secs > 0.01 {
        (playback_position_secs.round() as u32).min(duration_secs)
    } else {
        0
    };
    let time_str = format!("{}:{:02} / {}:{:02}", shown_secs / 60, shown_secs % 60, duration_secs / 60, duration_secs % 60);
    let speed_str = if (playback_speed - 1.5).abs() < 0.05 {
        "1.5x"
    } else if (playback_speed - 2.0).abs() < 0.05 {
        "2x"
    } else {
        "1x"
    };

    let top_row = div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .min_w(px(280.0))
        .child(
            div()
                .id(SharedString::from(format!("voice-play-{}", msg_id)))
                .w(px(38.0))
                .h(px(38.0))
                .rounded_full()
                .bg(rgb(play_btn_bg))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(play_btn_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_play(this, MediaCardAction::ToggleVoicePlay(msg_id), cx);
                }))
                .child(tg_icon(
                    if is_playing { IconName::Pause } else { IconName::Play },
                    17.0,
                    play_icon_fg,
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .flex_1()
                .child(
                    div()
                        .flex()
                        .items_end()
                        .h(px(26.0))
                        .gap(px(1.0))
                        .children(bars.into_iter().enumerate().map(|(idx, val)| {
                            let bar_h = 3.0 + (val as f32 / 31.0) * 21.0;
                            let act_seek = on_action.clone();
                            let bar_pct = (idx as f32 + 0.5) / 100.0;
                            div()
                                .id(SharedString::from(format!("vbar-{}-{}", msg_id, idx)))
                                .w(px(1.6))
                                .h(px(bar_h))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(if idx < active_bars {
                                    rgba((played_fg << 8) | 0xFF)
                                } else {
                                    unplayed_fg
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_seek(this, MediaCardAction::SeekVoice(msg_id, bar_pct), cx);
                                }))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(sub_fg))
                                .child(time_str),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("voice-spd-{}", msg_id)))
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(spd_bg)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_spd(this, MediaCardAction::CycleVoiceSpeed(msg_id), cx);
                                }))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(spd_fg))
                                .child(speed_str),
                        ),
                ),
        );

    let clean_transcript = transcript
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(t) = clean_transcript else {
        return top_row.into_any_element();
    };
    let preview: String = if t.chars().count() > 600 {
        format!("{}…", t.chars().take(600).collect::<String>())
    } else {
        t.to_string()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .min_w(px(280.0))
        .max_w(px(360.0))
        .child(top_row)
        .child(div().h(px(1.0)).w_full().bg(divider_bg))
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(rgb(body_fg))
                .child(preview),
        )
        .into_any_element()
}

/// Renders a canonical 240px circular Round Video Note bubble (`TD-F36`).
#[allow(clippy::too_many_arguments)]
pub fn render_video_note_card<V: 'static>(
    msg_id: u64,
    url: &str,
    local_path: Option<&str>,
    duration_secs: u32,
    diameter: u32,
    playback_position_secs: f32,
    is_playing: bool,
    is_muted: bool,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let size = (diameter.clamp(180, 240)) as f32;
    let src = resolve_image_source(url, local_path);
    let act_play = on_action.clone();
    let act_mute = on_action.clone();
    let act_open = on_action;
    let open_url = url.to_string();

    let shown_secs = if is_playing || playback_position_secs > 0.1 {
        playback_position_secs.round().clamp(0.0, duration_secs as f32) as u32
    } else {
        duration_secs
    };
    let time_label = format!("{}:{:02}", shown_secs / 60, shown_secs % 60);
    let ring_color = if is_playing {
        rgb(palette.accent)
    } else {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.22)
    };

    div()
        .id(SharedString::from(format!("video-note-{msg_id}")))
        .relative()
        .w(px(size))
        .h(px(size))
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(0x0D1520))
        .border_2()
        .border_color(ring_color)
        .shadow_md()
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .on_click(cx.listener(move |this, _, _, cx| {
            act_play(this, MediaCardAction::ToggleVideoNotePlay(msg_id), cx);
        }))
        .when_some(src, |el, s| {
            el.child(img(s).size_full().object_fit(ObjectFit::Cover))
        })
        .child(
            div()
                .w(px(50.0))
                .h(px(50.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, if is_playing { 0.35 } else { 0.58 }))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(
                    if is_playing { IconName::Pause } else { IconName::Play },
                    22.0,
                    0xFFFFFF,
                )),
        )
        .child(
            div()
                .id(SharedString::from(format!("video-note-open-{msg_id}")))
                .absolute()
                .top(px(16.0))
                .right(px(28.0))
                .w(px(26.0))
                .h(px(26.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_open(
                        this,
                        MediaCardAction::OpenViewer {
                            msg_id,
                            url: open_url.clone(),
                            is_video: true,
                            album_index: None,
                        },
                        cx,
                    );
                }))
                .child(tg_icon(IconName::ScreenShare, 13.0, 0xFFFFFF)),
        )
        .child(
            div()
                .id(SharedString::from(format!("video-note-mute-{msg_id}")))
                .absolute()
                .bottom(px(16.0))
                .left(px(28.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.62))
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_mute(this, MediaCardAction::ToggleVideoNoteMute(msg_id), cx);
                }))
                .child(tg_icon(
                    if is_muted { IconName::Mute } else { IconName::Speaker },
                    12.0,
                    0xFFFFFF,
                ))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .child(time_label),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_audio_card<V: 'static>(
    msg_id: u64,
    duration_secs: u32,
    title: Option<&str>,
    performer: Option<&str>,
    size_bytes: u64,
    playback_position_secs: f32,
    is_playing: bool,
    playback_speed: f32,
    palette: &TdesktopThemePalette,
    is_outgoing: bool,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let progress = if duration_secs > 0 {
        (playback_position_secs / duration_secs as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let track_title = title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Audio Track");
    let artist = performer
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Unknown Artist");
    let pos = playback_position_secs.round().max(0.0) as u32;
    let time_str = format!(
        "{}:{:02} / {}:{:02}",
        pos / 60,
        pos % 60,
        duration_secs / 60,
        duration_secs % 60
    );
    let sub_str = if size_bytes > 0 {
        format!("{} · {} · {}", artist, time_str, format_file_size(size_bytes))
    } else {
        format!("{} · {}", artist, time_str)
    };
    let speed_str = if (playback_speed - 1.5).abs() < 0.1 {
        "1.5x"
    } else if (playback_speed - 2.0).abs() < 0.1 {
        "2x"
    } else {
        "1x"
    };
    let is_apple_out = palette.is_apple_style() && is_outgoing;
    let fg = if is_apple_out {
        palette.msg_out_fg
    } else {
        palette.text_primary
    };
    let sub_fg = if is_apple_out {
        palette.msg_out_secondary_fg
    } else {
        palette.text_secondary
    };
    let play_btn_bg = if is_apple_out { 0xFFFFFF } else { palette.accent };
    let play_icon_fg = if is_apple_out { palette.accent } else { 0xFFFFFF };
    let spd_bg = if is_apple_out {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.22)
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16)
    };
    let spd_fg = if is_apple_out { palette.msg_out_fg } else { palette.accent };
    let bar_bg = if is_apple_out {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.28)
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.45)
    };
    let act_play = on_action.clone();
    let act_spd = on_action.clone();
    let act_seek = on_action;

    div()
        .id(SharedString::from(format!("audio-card-{msg_id}")))
        .flex()
        .items_center()
        .gap(px(10.0))
        .min_w(px(250.0))
        .max_w(px(340.0))
        .py(px(2.0))
        .child(
            div()
                .id(SharedString::from(format!("audio-play-{msg_id}")))
                .w(px(40.0))
                .h(px(40.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(rgb(play_btn_bg))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_play(this, MediaCardAction::ToggleAudioPlay(msg_id), cx);
                }))
                .child(tg_icon(
                    if is_playing { IconName::Pause } else { IconName::Play },
                    18.0,
                    play_icon_fg,
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(fg))
                                .truncate()
                                .child(track_title.to_string()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("audio-speed-{msg_id}")))
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(spd_bg)
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(spd_fg))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_spd(this, MediaCardAction::CycleAudioSpeed(msg_id), cx);
                                }))
                                .child(speed_str),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("audio-bar-{msg_id}")))
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(bar_bg)
                        .overflow_hidden()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = if progress >= 0.9 { 0.0 } else { (progress + 0.2).min(1.0) };
                            act_seek(this, MediaCardAction::SeekAudio(msg_id, next), cx);
                        }))
                        .child(
                            div()
                                .h_full()
                                .w(relative(progress))
                                .rounded_full()
                                .bg(rgb(palette.accent)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(sub_fg))
                        .truncate()
                        .child(sub_str),
                ),
        )
        .into_any_element()
}

pub fn render_sticker_card(
    msg_id: u64,
    file_id: &str,
    local_path: Option<&str>,
    emoji: &str,
    width: u32,
    height: u32,
    is_animated: bool,
    is_video: bool,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    let aspect = if width > 0 && height > 0 {
        width as f32 / height as f32
    } else {
        1.0
    };
    let (w, h) = if aspect >= 1.0 {
        (196.0_f32, (196.0 / aspect).clamp(112.0, 196.0))
    } else {
        ((196.0 * aspect).clamp(112.0, 196.0), 196.0_f32)
    };
    let img_src = resolve_image_source(file_id, local_path);
    let badge = if is_video {
        Some("VID")
    } else if is_animated {
        Some("ANIM")
    } else {
        None
    };

    div()
        .id(SharedString::from(format!("sticker-card-{msg_id}")))
        .relative()
        .w(px(w))
        .h(px(h))
        .flex()
        .items_center()
        .justify_center()
        .when_some(img_src.clone(), |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Contain))
        })
        .when(img_src.is_none(), |el| {
            el.rounded(px(18.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.08))
                .text_size(px(76.0))
                .child(if emoji.trim().is_empty() { "✨".to_string() } else { emoji.to_string() })
        })
        .when_some(badge, |el, label| {
            el.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                    .text_size(px(9.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(label),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_animation_card<V: 'static>(
    msg_id: u64,
    file_id: &str,
    local_path: Option<&str>,
    width: u32,
    height: u32,
    duration_secs: u32,
    caption: Option<&str>,
    is_spoiler_media: bool,
    invert_caption: bool,
    max_card_width: f32,
    revealed_spoilers: &HashSet<(u64, usize)>,
    expanded_quotes: &HashSet<(u64, usize)>,
    copied_code_msg: Option<u64>,
    explicit_entities: &[RichEntity],
    palette: &TdesktopThemePalette,
    lang_id: &str,
    is_outgoing: bool,
    text_selection: Option<&RichTextSelectionContext>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, MediaCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_apple = palette.is_apple_style();
    let has_caption = caption.is_some_and(|c| !c.trim().is_empty());
    let aspect = if width > 0 && height > 0 {
        width as f32 / height as f32
    } else {
        1.33
    };
    let render_w = DEFAULT_ANIMATION_CARD_WIDTH
        .min(max_card_width.max(160.0))
        .clamp(160.0, 410.0);
    let render_h = (render_w / aspect).clamp(140.0, 280.0);
    let img_src = resolve_image_source(file_id, local_path);
    let spoiler_revealed = !is_spoiler_media || revealed_spoilers.contains(&(msg_id, usize::MAX));
    let url_owned = file_id.to_string();
    let act_click = on_action.clone();
    let pill_label = if duration_secs > 0 {
        format!("GIF · {}s", duration_secs)
    } else {
        "GIF".to_string()
    };

    let gif_box = div()
        .id(SharedString::from(format!("gif-card-{msg_id}")))
        .relative()
        .w(px(render_w))
        .h(px(render_h))
        .when(is_apple && !has_caption, |el| el.rounded(px(18.0)))
        .when(is_apple && has_caption && !invert_caption, |el| {
            el.rounded_tl(px(18.0)).rounded_tr(px(18.0))
        })
        .when(is_apple && has_caption && invert_caption, |el| {
            el.rounded_bl(px(18.0)).rounded_br(px(18.0))
        })
        .when(!is_apple, |el| el.rounded(px(12.0)))
        .overflow_hidden()
        .bg(TdesktopThemePalette::rgba_with_alpha(palette.modal_bg, 0.92))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            if !spoiler_revealed {
                act_click(this, MediaCardAction::ToggleSpoilerMedia(msg_id), cx);
            } else {
                act_click(
                    this,
                    MediaCardAction::OpenViewer {
                        msg_id,
                        url: url_owned.clone(),
                        is_video: false,
                        album_index: None,
                    },
                    cx,
                );
            }
        }))
        .when_some(img_src.clone(), |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(img_src.is_none(), |el| {
            el.flex()
                .items_center()
                .justify_center()
                .text_size(px(28.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(palette.text_secondary))
                .child("GIF")
        })
        .child(
            div()
                .absolute()
                .top(px(8.0))
                .left(px(8.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.62))
                .text_size(px(10.5))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(pill_label),
        )
        .when(!spoiler_revealed, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x0D1520, 0.92))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(rgb(0xFFFFFF))
                    .child(tr_key_or(lang_id, "lng_media_spoiler_tap", "Tap to view")),
            )
        });

    let caption_el = caption.filter(|c| !c.trim().is_empty()).map(|cap| {
        let act_rt = on_action.clone();
        let body = render_rich_message_body_with_selection(
            msg_id,
            cap,
            explicit_entities,
            revealed_spoilers,
            expanded_quotes,
            copied_code_msg,
            palette,
            lang_id,
            is_outgoing,
            text_selection,
            cx,
            move |this, r_act, cx| act_rt(this, MediaCardAction::RichText(r_act), cx),
        );
        if is_apple {
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(13.0))
                .when(invert_caption, |d| d.pt(px(8.0)))
                .when(!invert_caption, |d| d.pb(px(2.0)))
                .child(body)
                .into_any_element()
        } else {
            div().w_full().min_w(px(0.0)).child(body).into_any_element()
        }
    });

    let mut col = div()
        .w(px(render_w))
        .min_w(px(render_w))
        .max_w(px(render_w))
        .flex()
        .flex_col()
        .gap(px(if is_apple { 8.0 } else { 6.0 }));
    if invert_caption {
        if let Some(c) = caption_el {
            col = col.child(c);
        }
        col = col.child(gif_box);
    } else {
        col = col.child(gif_box);
        if let Some(c) = caption_el {
            col = col.child(c);
        }
    }
    col.into_any_element()
}
