//! Persistent Global Floating Audio Player Bar (`TD-F59`), backed by
//! `gpui_telegram_media::MediaPlayerPanelPlayer`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_media::media::player::media_player_panel::{
    MediaPlayerPanelPlayer, PlaylistItem,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

#[derive(Debug, Clone, PartialEq)]
pub struct AudioBarTrack {
    pub msg_id: u64,
    pub chat_id: u64,
    pub file_id: String,
    pub title: String,
    pub performer: String,
    pub duration_ms: i64,
    pub is_voice: bool,
    pub waveform_5bit: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AudioPlayerBarAction {
    TogglePlayPause,
    Prev,
    Next,
    SeekRatio(f32),
    CycleSpeed,
    TogglePlaylist,
    SelectTrack(usize),
    JumpToSource { chat_id: u64, msg_id: u64 },
    Close,
}

fn format_time_mm_ss(ms: i64) -> String {
    let total_secs = (ms.max(0) / 1000) as u64;
    format!("{}:{:02}", total_secs / 60, total_secs % 60)
}

pub struct GlobalAudioPlayerBar {
    pub is_visible: bool,
    pub tracks: Vec<AudioBarTrack>,
    pub current_index: usize,
    pub is_playing: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub speed: f64,
    pub volume: f32,
    pub playlist_open: bool,
    pub panel_model: MediaPlayerPanelPlayer,
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub playback_error: Option<String>,
    pub pending_action: Option<AudioPlayerBarAction>,
}

impl Default for GlobalAudioPlayerBar {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalAudioPlayerBar {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            tracks: Vec::new(),
            current_index: 0,
            is_playing: false,
            position_ms: 0,
            duration_ms: 0,
            speed: 1.0,
            volume: 1.0,
            playlist_open: false,
            panel_model: MediaPlayerPanelPlayer::new(),
            palette: TdesktopThemePalette::default(),
            lang_id: "en".to_string(),
            playback_error: None,
            pending_action: None,
        }
    }

    pub fn set_playlist(&mut self, tracks: Vec<AudioBarTrack>, start_index: usize) {
        let playlist_items: Vec<PlaylistItem> = tracks
            .iter()
            .map(|t| PlaylistItem {
                id: t.msg_id,
                title: t.title.clone(),
                performer: t.performer.clone(),
                duration_seconds: (t.duration_ms.max(0) / 1000) as i32,
            })
            .collect();
        self.tracks = tracks;
        self.panel_model.set_items(playlist_items);
        self.playback_error = None;
        if self.tracks.is_empty() {
            self.current_index = 0;
            self.duration_ms = 0;
            self.position_ms = 0;
            self.is_playing = false;
            self.is_visible = false;
            self.playlist_open = false;
            self.panel_model.hide();
        } else {
            let clamped = start_index.min(self.tracks.len() - 1);
            self.current_index = clamped;
            self.panel_model.select_index(clamped);
            self.duration_ms = self.tracks[clamped].duration_ms.max(0);
            self.position_ms = 0;
            self.is_visible = true;
        }
    }

    pub fn current_track(&self) -> Option<&AudioBarTrack> {
        self.tracks.get(self.current_index)
    }

    pub fn pause_playback(&mut self) {
        self.is_playing = false;
    }

    /// Clears playlist, hides the global audio bar, and resets state on account switch/logout.
    pub fn reset_for_account_boundary(&mut self) {
        self.set_playlist(Vec::new(), 0);
        self.speed = 1.0;
        self.pending_action = None;
        self.playback_error = None;
    }

    pub fn report_playback_error(&mut self, error: impl Into<String>) {
        self.is_playing = false;
        self.playback_error = Some(error.into());
    }

    pub fn clear_playback_error(&mut self) {
        self.playback_error = None;
    }

    pub fn sync_progress(&mut self, position_ms: i64, duration_ms: i64, is_playing: bool) {
        if !self.speed.is_finite() || self.speed <= 0.0 {
            self.speed = 1.0;
        }
        if duration_ms > 0 {
            self.duration_ms = duration_ms;
        }
        self.position_ms = if self.duration_ms > 0 {
            position_ms.clamp(0, self.duration_ms)
        } else {
            position_ms.max(0)
        };
        if is_playing {
            self.playback_error = None;
        }
        self.is_playing = is_playing;
    }

    pub fn cycle_speed(&mut self) -> f64 {
        self.speed = if (self.speed - 1.0).abs() < 0.05 {
            1.5
        } else if (self.speed - 1.5).abs() < 0.05 {
            2.0
        } else {
            1.0
        };
        self.speed
    }

    pub fn next_track(&mut self) -> Option<&AudioBarTrack> {
        if self.current_index + 1 < self.tracks.len() {
            self.current_index += 1;
            self.panel_model.select_index(self.current_index);
            self.position_ms = 0;
            self.duration_ms = self.tracks[self.current_index].duration_ms.max(0);
            self.playback_error = None;
            self.tracks.get(self.current_index)
        } else {
            None
        }
    }

    pub fn prev_track(&mut self) -> Option<&AudioBarTrack> {
        if self.current_index > 0 {
            self.current_index -= 1;
            self.panel_model.select_index(self.current_index);
            self.position_ms = 0;
            self.duration_ms = self.tracks[self.current_index].duration_ms.max(0);
            self.playback_error = None;
            self.tracks.get(self.current_index)
        } else {
            None
        }
    }

    pub fn select_track(&mut self, index: usize) -> Option<&AudioBarTrack> {
        if index < self.tracks.len() {
            self.current_index = index;
            self.panel_model.select_index(index);
            self.position_ms = 0;
            self.duration_ms = self.tracks[index].duration_ms.max(0);
            self.playback_error = None;
            self.tracks.get(index)
        } else {
            None
        }
    }

    pub fn emit_jump_to_source(&mut self) -> Option<AudioPlayerBarAction> {
        let track = self.current_track()?;
        let act = AudioPlayerBarAction::JumpToSource {
            chat_id: track.chat_id,
            msg_id: track.msg_id,
        };
        self.pending_action = Some(act.clone());
        Some(act)
    }

    pub fn take_action(&mut self) -> Option<AudioPlayerBarAction> {
        self.pending_action.take()
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.lang_id = lang_id.into();
    }

    pub fn close(&mut self) {
        self.is_visible = false;
        self.is_playing = false;
        self.playlist_open = false;
        self.playback_error = None;
        self.panel_model.hide();
    }
}

impl Render for GlobalAudioPlayerBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let lang = self.lang_id.clone();
        let cur = self.current_track().cloned();
        let title = cur
            .as_ref()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| tr_str(&lang, "音频播放", "Audio").to_string());
        let performer = cur
            .as_ref()
            .map(|t| t.performer.clone())
            .unwrap_or_default();
        let jump_target = cur.as_ref().map(|t| (t.chat_id, t.msg_id));
        let has_prev = self.current_index > 0;
        let has_next = self.current_index + 1 < self.tracks.len();
        let raw_progress = if self.duration_ms > 0 {
            self.position_ms as f32 / self.duration_ms as f32
        } else {
            0.0
        };
        let progress = if raw_progress.is_finite() {
            raw_progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let playback_err_label = self.playback_error.clone();
        let active_segs = (progress * 20.0).round() as usize;
        let speed_label = if (self.speed - 1.5).abs() < 0.05 {
            "1.5x"
        } else if (self.speed - 2.0).abs() < 0.05 {
            "2x"
        } else {
            "1x"
        };
        let track_count = self.tracks.len();
        let playlist_open = self.playlist_open;
        let cur_idx = self.current_index;
        let tracks_snapshot = self.tracks.clone();

        div()
            .id("global-audio-player-bar-wrap")
            .w_full()
            .flex()
            .flex_col()
            .bg(rgb(pal.top_bar_bg))
            .border_b_1()
            .border_color(pal.separator_rgba())
            .child(
                div()
                    .id("global-audio-player-bar")
                    .w_full()
                    .h(px(40.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("audio-bar-prev")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .when(has_prev, |el| {
                                        el.hover(move |s| s.bg(rgb(pal.hover_bg)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pending_action =
                                                    Some(AudioPlayerBarAction::Prev);
                                                cx.notify();
                                            }))
                                    })
                                    .child(tg_icon(
                                        IconName::BackArrow,
                                        14.0,
                                        if has_prev { pal.text_primary } else { pal.text_secondary },
                                    )),
                            )
                            .child(
                                div()
                                    .id("audio-bar-play-pause")
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(rgb(pal.accent))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(AudioPlayerBarAction::TogglePlayPause);
                                        cx.notify();
                                    }))
                                    .child(tg_icon(
                                        if self.is_playing {
                                            IconName::Pause
                                        } else {
                                            IconName::Play
                                        },
                                        14.0,
                                        0xFFFFFF,
                                    )),
                            )
                            .child(
                                div()
                                    .id("audio-bar-next")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .when(has_next, |el| {
                                        el.hover(move |s| s.bg(rgb(pal.hover_bg)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pending_action =
                                                    Some(AudioPlayerBarAction::Next);
                                                cx.notify();
                                            }))
                                    })
                                    .child(tg_icon(
                                        IconName::ChevronRight,
                                        14.0,
                                        if has_next { pal.text_primary } else { pal.text_secondary },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("audio-bar-meta-jump")
                            .min_w(px(110.0))
                            .max_w(px(210.0))
                            .overflow_hidden()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some((chat_id, msg_id)) = jump_target {
                                    this.pending_action = Some(
                                        AudioPlayerBarAction::JumpToSource { chat_id, msg_id },
                                    );
                                    cx.notify();
                                }
                            }))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(title),
                            )
                            .when(!performer.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .truncate()
                                        .child(performer),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(16.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .children((0..20).map(|idx| {
                                        let ratio = (idx as f32 + 0.5) / 20.0;
                                        div()
                                            .id(SharedString::from(format!("audio-bar-seg-{idx}")))
                                            .flex_1()
                                            .h(px(4.0))
                                            .rounded_full()
                                            .cursor_pointer()
                                            .bg(if idx < active_segs {
                                                rgb(pal.accent)
                                            } else {
                                                pal.separator_rgba()
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pending_action =
                                                    Some(AudioPlayerBarAction::SeekRatio(ratio));
                                                cx.notify();
                                            }))
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(if playback_err_label.is_some() {
                                        pal.danger
                                    } else {
                                        pal.text_secondary
                                    }))
                                    .child(if let Some(ref err_msg) = playback_err_label {
                                        err_msg.clone()
                                    } else {
                                        format!(
                                            "{} / {}",
                                            format_time_mm_ss(self.position_ms),
                                            format_time_mm_ss(self.duration_ms)
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("audio-bar-speed")
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(rgb(pal.input_bg))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(AudioPlayerBarAction::CycleSpeed);
                                        cx.notify();
                                    }))
                                    .child(speed_label),
                            )
                            .when(track_count > 1, |el| {
                                el.child(
                                    div()
                                        .id("audio-bar-playlist")
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(if playlist_open {
                                            rgb(pal.accent)
                                        } else {
                                            rgb(pal.input_bg)
                                        })
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(if playlist_open {
                                            rgb(0xFFFFFF)
                                        } else {
                                            rgb(pal.text_primary)
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.playlist_open = !this.playlist_open;
                                            if this.playlist_open {
                                                this.panel_model.show();
                                            } else {
                                                this.panel_model.hide();
                                            }
                                            this.pending_action =
                                                Some(AudioPlayerBarAction::TogglePlaylist);
                                            cx.notify();
                                        }))
                                        .child(format!("{}/{}", cur_idx + 1, track_count)),
                                )
                            })
                            .child(
                                div()
                                    .id("audio-bar-close")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded_full()
                                    .hover(move |s| s.bg(rgb(pal.hover_bg)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_action = Some(AudioPlayerBarAction::Close);
                                        cx.notify();
                                    }))
                                    .child(tg_icon(IconName::Close, 13.0, pal.text_secondary)),
                            ),
                    ),
            )
            .when(playlist_open && !tracks_snapshot.is_empty(), |wrap| {
                wrap.child(
                    div()
                        .id("audio-bar-playlist-drawer")
                        .w_full()
                        .max_h(px(180.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .border_t_1()
                        .border_color(pal.separator_rgba())
                        .bg(rgb(pal.window_bg))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(tracks_snapshot.into_iter().enumerate().take(8).map(
                            |(idx, tr)| {
                                let is_cur = idx == cur_idx;
                                div()
                                    .id(SharedString::from(format!("audio-pl-row-{idx}")))
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(if is_cur {
                                        rgb(pal.hover_bg)
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pending_action =
                                            Some(AudioPlayerBarAction::SelectTrack(idx));
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(if is_cur {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_cur {
                                                rgb(pal.accent)
                                            } else {
                                                rgb(pal.text_primary)
                                            })
                                            .child(format!("{} — {}", tr.title, tr.performer)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(format_time_mm_ss(tr.duration_ms)),
                                    )
                            },
                        )),
                )
            })
            .into_any_element()
    }
}
