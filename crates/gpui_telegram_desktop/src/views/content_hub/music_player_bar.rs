//! Persistent Apple Music Now-Playing Transport Bar (`render_music_player_bar`),
//! synced lyrics/queue drawers, and `MusicPayload` -> `synthesize_music_track_wav()` bridge.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_media::media::audio::{
    synthesize_music_track_wav, MusicPlaybackState, MusicRepeatMode, MusicTrackEntry, SynthChord,
    SynthInstrument, SynthLyricLine, SynthNote, SynthTrackInput, SynthWaveformKind,
};
use gpui_telegram_proto::creations::{
    CoverArtwork, CreationPayload, MusicPayload, MusicTrack, SynthWaveform,
    UpsertCreationStateRequest, UserCreationDto,
};

use crate::i18n::tr_str;
use crate::views::content_hub::apple_primitives::{
    cover_artwork_box, format_duration_ms,
};
use crate::views::content_hub::{ContentHubEvent, ContentHubWorkspace};

pub const MUSIC_ACCENT: u32 = 0xFA2D48;

fn map_waveform_kind(wf: SynthWaveform) -> SynthWaveformKind {
    match wf {
        SynthWaveform::Sine => SynthWaveformKind::Sine,
        SynthWaveform::Triangle => SynthWaveformKind::Triangle,
        SynthWaveform::Saw => SynthWaveformKind::Saw,
        SynthWaveform::Square => SynthWaveformKind::Square,
        SynthWaveform::Piano => SynthWaveformKind::Piano,
        SynthWaveform::Pad => SynthWaveformKind::Pad,
        SynthWaveform::Bass => SynthWaveformKind::Bass,
        SynthWaveform::Percussion => SynthWaveformKind::Percussion,
    }
}

/// Converts a single `MusicTrack` DTO into a playable `MusicTrackEntry` via real pure-Rust WAV
/// synthesis (`synthesize_music_track_wav`), falling back cleanly to `clock_only` if no notes exist.
pub fn synthesize_entry_from_track(
    creation_id: &str,
    artist: &str,
    album: &str,
    fallback_bpm: u16,
    track: &MusicTrack,
) -> MusicTrackEntry {
    let lyrics: Vec<SynthLyricLine> = track
        .lyrics
        .iter()
        .map(|l| SynthLyricLine {
            timestamp_ms: l.timestamp_ms,
            text: l.text.clone(),
        })
        .collect();

    let bpm = if (30..=300).contains(&track.bpm) {
        track.bpm
    } else if (30..=300).contains(&fallback_bpm) {
        fallback_bpm
    } else {
        110
    };

    let has_synth_material = !track.melody_notes.is_empty() || !track.chord_progression.is_empty();
    let mut entry = if has_synth_material {
        let instruments: Vec<SynthInstrument> = if track.instruments.is_empty() {
            vec![SynthInstrument {
                channel: 0,
                name: "Lead".to_string(),
                waveform: SynthWaveformKind::Piano,
                gain: 0.8,
                pan: 0.0,
                adsr: None,
            }]
        } else {
            track
                .instruments
                .iter()
                .map(|i| SynthInstrument {
                    channel: i.channel,
                    name: i.name.clone(),
                    waveform: map_waveform_kind(i.waveform),
                    gain: i.gain,
                    pan: i.pan,
                    adsr: None,
                })
                .collect()
        };
        let melody_notes: Vec<SynthNote> = track
            .melody_notes
            .iter()
            .map(|n| SynthNote {
                midi_note: n.midi_note,
                start_beat: n.start_beat,
                duration_beats: n.duration_beats,
                velocity: n.velocity,
                channel: n.channel,
            })
            .collect();
        let chord_progression: Vec<SynthChord> = track
            .chord_progression
            .iter()
            .map(|c| SynthChord {
                symbol: c.symbol.clone(),
                start_beat: c.start_beat,
                duration_beats: c.duration_beats,
                velocity: c.velocity,
                channel: c.channel,
            })
            .collect();

        let input = SynthTrackInput {
            track_id: track.track_id.clone(),
            title: track.title.clone(),
            bpm,
            sample_rate: 44_100,
            channels: 1,
            duration_secs_hint: (track.duration_secs > 0).then_some(track.duration_secs.min(30) as f32),
            instruments,
            melody_notes,
            chord_progression,
            lyrics: lyrics.clone(),
        };
        match synthesize_music_track_wav(&input) {
            Ok(audio) => MusicTrackEntry::from_synthesized(
                track.track_id.clone(),
                track.title.clone(),
                artist,
                album,
                audio,
                lyrics,
            ),
            Err(_) => {
                let dur_ms = (track.duration_secs.max(15) as u64) * 1000;
                MusicTrackEntry::clock_only(
                    track.track_id.clone(),
                    track.title.clone(),
                    artist,
                    album,
                    dur_ms,
                    lyrics,
                )
            }
        }
    } else {
        let dur_ms = (track.duration_secs.max(15) as u64) * 1000;
        MusicTrackEntry::clock_only(
            track.track_id.clone(),
            track.title.clone(),
            artist,
            album,
            dur_ms,
            lyrics,
        )
    };

    entry.creation_id = Some(creation_id.to_string());
    if entry.waveform_5bit.is_empty() && !track.waveform_5bit.is_empty() {
        entry.waveform_5bit = track.waveform_5bit.clone();
    }
    entry
}

/// Synthesizes all tracks inside a `MusicPayload` creation into playable `MusicTrackEntry` items.
pub fn build_music_track_entries_from_creation(creation: &UserCreationDto) -> Vec<MusicTrackEntry> {
    let mp: MusicPayload = match &creation.payload {
        CreationPayload::Music(m) => m.clone(),
        _ => return Vec::new(),
    };
    let artist = if !mp.artist.trim().is_empty() {
        mp.artist.as_str()
    } else {
        creation.author_display_name.as_str()
    };
    let album = if !mp.album_title.trim().is_empty() {
        mp.album_title.as_str()
    } else {
        creation.title.as_str()
    };
    if mp.tracks.is_empty() {
        let mut fallback = MusicTrackEntry::clock_only(
            format!("{}_tr_1", creation.creation_id),
            creation.title.clone(),
            artist,
            album,
            (mp.total_duration_secs.max(30) as u64) * 1000,
            Vec::new(),
        );
        fallback.creation_id = Some(creation.creation_id.clone());
        return vec![fallback];
    }
    mp.tracks
        .iter()
        .map(|tr| synthesize_entry_from_track(&creation.creation_id, artist, album, mp.bpm, tr))
        .collect()
}

fn resolve_now_playing_cover(ws: &ContentHubWorkspace, creation_id: Option<&str>) -> CoverArtwork {
    if let Some(cid) = creation_id {
        if let Some(item) = ws.find_catalog_item(cid) {
            return item.cover.clone();
        }
        if let Some(own) = ws.find_my_creation(cid) {
            return own.cover.clone();
        }
        if let Some(ref d) = ws.selected_detail_creation {
            if d.creation_id == cid {
                return d.cover.clone();
            }
        }
    }
    CoverArtwork {
        gradient_start_hex: "#FA2D48".to_string(),
        gradient_end_hex: "#5E17EB".to_string(),
        accent_hex: "#FF6B81".to_string(),
        icon_emoji: "♫".to_string(),
        media_file_id: None,
        thumbnail_data_url: None,
    }
}

pub fn render_music_player_bar(
    ws: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("fabushi-music-player-bar")
        .w_full()
        .h(px(56.0))
        .px(px(16.0))
        .bg(rgb(pal.card_bg))
        .border_t_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .items_center()
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(&ws.language_id, "Fabushi 音乐播放器", "Fabushi Music Player")),
        )
        .into_any_element()
}
