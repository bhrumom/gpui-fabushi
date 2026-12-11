use crate::atproto_bridge::auth_bridge::verify_legacy_human_session;
use crate::atproto_bridge::creations_bridge::{
    on_creation_approved, on_creation_unpublished_or_deleted,
};
use crate::db::CreationOpError;
use crate::db::social_store::MediaMetadataDto;
use crate::routes::creator_bot::{
    build_default_book_payload, build_default_game_payload, build_default_music_payload,
    compute_book_word_count, map_synth_waveform, resolve_owner_display_name,
};
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::search::PublicCatalogSearchService;
use crate::server::{AppState, AuthBearer};
use atproto_core::lexicon::tools_ozone::team::TeamRole;
use atproto_relay::verify_admin_basic_auth;
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use gpui_telegram_core::types::UserId;
use gpui_telegram_media::{
    SynthChord, SynthInstrument, SynthLyricLine, SynthNote, SynthTrackInput,
    synthesize_music_track_wav,
};
use gpui_telegram_proto::creations::{MusicPayload, SyncedLyricLine};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_proto::{
    AppStoreCatalogResponse, AppStoreListingPayload, AppStoreMiniAppEntry, BookRichBlock,
    CatalogSortMode, CoverArtwork, CreateCreationRequest, CreateCreationReviewRequest,
    CreationKind, CreationPayload, CreationReviewStatus, CreationVisibility, GameCategory,
    GameEngineKind, PublicCatalogItemDto, ReviewDecisionRequest, SubmitGameScoreRequest,
    SubmitReviewRequest, SubmitReviewResponse, UpdateCreationRequest, UpsertCreationStateRequest,
    UserCreationDto,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

const ADHOC_WEBAPP_CATEGORY: &str = "__bot_inline_webapp__";

fn map_creation_err(err: CreationOpError) -> Response {
    match err {
        CreationOpError::NotFound => { err_resp(StatusCode::NOT_FOUND, "not_found", "Creation not found") }
        CreationOpError::Forbidden(msg) => err_resp(StatusCode::FORBIDDEN, "forbidden", msg),
        CreationOpError::RevisionConflict { expected, current } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "revision_conflict",
                "message": format!("expected revision {expected} does not match current revision {current}"),
                "expected_revision": expected,
                "current_revision": current,
            })),
        ).into_response(),
        CreationOpError::InvalidState { code, message } => { err_resp(StatusCode::CONFLICT, code, &message) }
        CreationOpError::ValidationFailed(errors) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "validation_failed",
                "message": "Creation failed review validation",
                "validation_errors": errors,
            })),
        ).into_response(),
        CreationOpError::BadRequest { code, message } => { err_resp(StatusCode::BAD_REQUEST, code, &message) }
        CreationOpError::Db(e) => map_telegram_err(e),
    }
}

fn parse_required_json<T: DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    if body.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "Request body cannot be empty",
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Malformed JSON payload: {e}"),
        )
    })
}

#[derive(Debug, Default, serde::Deserialize)]
struct EmptyActionBody {}

fn parse_optional_json<T: DeserializeOwned + Default>(body: &Bytes) -> Result<T, Response> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|e| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Malformed JSON payload: {e}"),
        )
    })
}

fn parse_optional_kind(params: &HashMap<String, String>) -> Result<Option<CreationKind>, Response> {
    let Some(raw) = params.get("kind").map(|s| s.trim()) else {
        return Ok(None);
    };
    if raw.is_empty() || raw.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    CreationKind::parse(raw).map(Some).ok_or_else(|| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_kind",
            &format!("Unknown creation kind '{raw}'"),
        )
    })
}

fn parse_optional_status(
    params: &HashMap<String, String>,
    default_status: Option<CreationReviewStatus>,
) -> Result<Option<CreationReviewStatus>, Response> {
    let Some(raw) = params.get("status").map(|s| s.trim()) else {
        return Ok(default_status);
    };
    if raw.is_empty() {
        return Ok(default_status);
    }
    if raw.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    CreationReviewStatus::parse(raw).map(Some).ok_or_else(|| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_status",
            &format!("Unknown review status '{raw}'"),
        )
    })
}

fn parse_sort_mode(params: &HashMap<String, String>) -> Result<CatalogSortMode, Response> {
    let Some(raw) = params.get("sort").map(|s| s.trim()) else {
        return Ok(CatalogSortMode::Featured);
    };
    if raw.is_empty() {
        return Ok(CatalogSortMode::Featured);
    }
    CatalogSortMode::parse(raw).ok_or_else(|| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_sort",
            &format!("Unknown catalog sort mode '{raw}'"),
        )
    })
}

fn parse_clamped_limit(
    params: &HashMap<String, String>,
    default_limit: usize,
    max_limit: usize,
) -> Result<usize, Response> {
    let Some(raw) = params.get("limit").map(|s| s.trim()) else {
        return Ok(default_limit);
    };
    if raw.is_empty() {
        return Ok(default_limit);
    }
    let parsed: i64 = raw.parse().map_err(|_| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_limit",
            "limit must be an integer",
        )
    })?;
    if parsed <= 0 {
        Ok(0)
    } else {
        Ok((parsed as usize).min(max_limit))
    }
}

fn parse_clamped_offset(params: &HashMap<String, String>) -> Result<usize, Response> {
    let Some(raw) = params.get("offset").map(|s| s.trim()) else {
        return Ok(0);
    };
    if raw.is_empty() {
        return Ok(0);
    }
    let parsed: i64 = raw.parse().map_err(|_| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_offset",
            "offset must be an integer",
        )
    })?;
    Ok(parsed.max(0) as usize)
}

fn emit_user_creation_changed(state: &AppState, dto: &UserCreationDto) {
    let event = UpdateEvent::UserCreationChanged {
        creation_id: dto.creation_id.clone(),
        owner_user_id: dto.owner_user_id,
        kind: dto.kind,
        review_status: dto.review_status,
        cloud_revision: dto.cloud_revision,
    };
    state.gateway_hub.broadcast_to_user(
        UserId(dto.owner_user_id as u64),
        WsServerFrame::Update(event),
    );
}

fn emit_public_catalog_changed(
    state: &AppState,
    creation_id: &str,
    kind: CreationKind,
    action: Option<&'static str>,
) {
    if let Some(act) = action {
        let event = UpdateEvent::PublicCatalogChanged {
            creation_id: creation_id.to_string(),
            kind,
            action: act.to_string(),
        };
        state
            .gateway_hub
            .broadcast_to_all(WsServerFrame::Update(event));
    }
}

// ============================================================================
// User Cloud Creations & Review FSM Handlers (/api/v1/creations/*)
// ============================================================================

#[derive(Debug, serde::Deserialize)]
struct ShorthandCreateCreationRequest {
    kind: CreationKind,
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    content_markdown: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    author_display_name: Option<String>,
    #[serde(default)]
    bpm: Option<u16>,
    #[serde(default)]
    album_title: Option<String>,
    #[serde(default)]
    visibility: CreationVisibility,
    #[serde(default)]
    creator_bot_user_id: Option<i64>,
    #[serde(default)]
    creator_chat_id: Option<i64>,
}

fn append_riff_junk_chunk(wav_bytes: &mut Vec<u8>, tag_payload: &[u8]) {
    if wav_bytes.len() < 12 || &wav_bytes[0..4] != b"RIFF" || &wav_bytes[8..12] != b"WAVE" {
        return;
    }
    if wav_bytes.len() % 2 != 0 {
        wav_bytes.push(0);
    }
    let mut chunk_data = tag_payload.to_vec();
    if chunk_data.len() % 2 != 0 {
        chunk_data.push(0);
    }
    let chunk_size = u32::try_from(chunk_data.len()).unwrap_or(u32::MAX);
    wav_bytes.extend_from_slice(b"JUNK");
    wav_bytes.extend_from_slice(&chunk_size.to_le_bytes());
    wav_bytes.extend_from_slice(&chunk_data);
    let new_riff_size = u32::try_from(wav_bytes.len().saturating_sub(8)).unwrap_or(u32::MAX);
    wav_bytes[4..8].copy_from_slice(&new_riff_size.to_le_bytes());
}

/// Ensures every track in a `MusicPayload` lacking an `audio_media_file_id` has a real playable
/// musical arrangement (falling back to `creator_bot::build_default_music_payload` when empty)
/// and synthesizes + persists a real WAV file into `state.cas` and `media_files`.
#[allow(clippy::too_many_arguments)]
async fn ensure_music_payload_playable_wav(
    state: &AppState,
    owner_uid: UserId,
    title: &str,
    summary: &str,
    author_display_name: &str,
    language: &str,
    payload: &mut MusicPayload,
    now_ms: i64,
) {
    let default_artist = if payload.artist.trim().is_empty() {
        author_display_name
    } else {
        payload.artist.trim()
    };
    let default_genre = Some(payload.primary_genre.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    for (idx, track) in payload.tracks.iter_mut().enumerate() {
        let already_has_audio = track
            .audio_media_file_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        if already_has_audio {
            continue;
        }
        if track.bpm == 0 && (30..=300).contains(&payload.bpm) {
            track.bpm = payload.bpm;
        }
        if !(30..=300).contains(&track.bpm) {
            continue;
        }
        if track.track_id.trim().is_empty() {
            track.track_id = format!("trk_{}", idx + 1);
        }

        if (track.melody_notes.is_empty() && track.chord_progression.is_empty())
            || track.instruments.is_empty()
        {
            let track_title = if track.title.trim().is_empty() {
                title
            } else {
                track.title.trim()
            };
            let track_key = Some(track.musical_key.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    Some(payload.musical_key.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let salt = owner_uid
                .0
                .wrapping_add((idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let fallback = build_default_music_payload(
                track_title,
                summary,
                default_artist,
                track.bpm,
                track_key,
                default_genre,
                language,
                salt,
            );
            if let Some(default_track) = fallback.tracks.into_iter().next() {
                if track.melody_notes.is_empty() && track.chord_progression.is_empty() {
                    track.melody_notes = default_track.melody_notes;
                    track.chord_progression = default_track.chord_progression;
                }
                if track.instruments.is_empty() {
                    track.instruments = default_track.instruments;
                }
                if track.musical_key.trim().is_empty() {
                    track.musical_key = default_track.musical_key;
                }
            }
        }

        if track.melody_notes.is_empty() && track.chord_progression.is_empty() {
            continue;
        }

        let synth_input = SynthTrackInput {
            track_id: track.track_id.clone(),
            title: track.title.clone(),
            bpm: track.bpm,
            sample_rate: 44_100,
            channels: 1,
            duration_secs_hint: Some(track.duration_secs.clamp(3, 12) as f32),
            instruments: track
                .instruments
                .iter()
                .map(|inst| SynthInstrument {
                    channel: inst.channel,
                    name: inst.name.clone(),
                    waveform: map_synth_waveform(inst.waveform),
                    gain: inst.gain,
                    pan: inst.pan,
                    adsr: None,
                })
                .collect(),
            melody_notes: track
                .melody_notes
                .iter()
                .map(|n| SynthNote {
                    midi_note: n.midi_note,
                    start_beat: n.start_beat,
                    duration_beats: n.duration_beats,
                    velocity: n.velocity,
                    channel: n.channel,
                })
                .collect(),
            chord_progression: track
                .chord_progression
                .iter()
                .map(|c| SynthChord {
                    symbol: c.symbol.clone(),
                    start_beat: c.start_beat,
                    duration_beats: c.duration_beats,
                    velocity: c.velocity,
                    channel: c.channel,
                })
                .collect(),
            lyrics: track
                .lyrics
                .iter()
                .map(|l| SynthLyricLine {
                    timestamp_ms: l.timestamp_ms,
                    text: l.text.clone(),
                })
                .collect(),
        };

        let Ok(synth) = synthesize_music_track_wav(&synth_input) else {
            continue;
        };
        track.waveform_5bit = synth.waveform_5bit.clone();
        let synthesized_secs = u32::try_from(synth.duration_ms.saturating_add(999) / 1000)
            .unwrap_or(u32::MAX)
            .max(3);
        if track.duration_secs < 3 || track.duration_secs < synthesized_secs {
            track.duration_secs = synthesized_secs;
        }

        let mut wav_bytes = synth.wav_bytes;
        let unique_tag = format!("owner:{}:{}", owner_uid.0, Uuid::new_v4().simple());
        append_riff_junk_chunk(&mut wav_bytes, unique_tag.as_bytes());
        if let Ok(media_id) = state.cas.store_blob(&wav_bytes).await {
            let meta = MediaMetadataDto {
                media_id: media_id.clone(),
                filename: format!("{}.wav", track.track_id),
                mime_type: "audio/wav".to_string(),
                size_bytes: wav_bytes.len() as u64,
                sha256: media_id.clone(),
                width: None,
                height: None,
                duration_seconds: Some(track.duration_secs),
                waveform: Some(track.waveform_5bit.clone()),
                thumbnail_data_url: None,
                is_voice: false,
                is_video_note: false,
                created_at_ms: now_ms,
            };
            if state.db.save_media_file(&meta, owner_uid, None).is_ok() {
                track.audio_media_file_id = Some(media_id);
            }
        }
    }

    let total_secs: u32 = payload
        .tracks
        .iter()
        .fold(0u32, |acc, t| acc.saturating_add(t.duration_secs));
    if total_secs > 0 {
        payload.total_duration_secs = total_secs;
    }
}

fn parse_create_creation_request(
    state: &AppState,
    user_id: UserId,
    body: &Bytes,
) -> Result<CreateCreationRequest, Response> {
    if body.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "Request body cannot be empty",
        ));
    }
    if let Ok(canonical) = serde_json::from_slice::<CreateCreationRequest>(body) {
        return Ok(canonical);
    }
    let sh: ShorthandCreateCreationRequest = serde_json::from_slice(body).map_err(|e| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Malformed JSON payload: {e}"),
        )
    })?;
    let title = sh.title.trim().to_owned();
    let summary = if sh.summary.trim().is_empty() {
        title.clone()
    } else {
        sh.summary.trim().to_owned()
    };
    let author_display_name = sh
        .author_display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| resolve_owner_display_name(&state.db, user_id));
    let language = sh
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_owned();
    let content_md = sh
        .content_markdown
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let payload = match sh.kind {
        CreationKind::Book => {
            let mut book =
                build_default_book_payload(&title, &summary, &author_display_name, &language);
            if let Some(md) = content_md
                && let Some(ch1) = book.chapters.first_mut()
                && let Some(p1) = ch1.pages.first_mut()
            {
                let mut blocks = Vec::new();
                for line in md.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(h) = trimmed.strip_prefix("## ") {
                        blocks.push(BookRichBlock::Heading {
                            level: 2,
                            text: h.trim().to_owned(),
                        });
                    } else if let Some(h) = trimmed.strip_prefix("# ") {
                        blocks.push(BookRichBlock::Heading {
                            level: 1,
                            text: h.trim().to_owned(),
                        });
                    } else {
                        blocks.push(BookRichBlock::Paragraph {
                            text: trimmed.to_owned(),
                        });
                    }
                }
                if !blocks.is_empty() {
                    p1.blocks = blocks;
                }
            }
            let (word_count, estimated_read_mins) = compute_book_word_count(&book.chapters);
            book.word_count = word_count;
            book.estimated_read_mins = estimated_read_mins;
            CreationPayload::Book(book)
        }
        CreationKind::Music => {
            let bpm = sh.bpm.filter(|b| (30..=300).contains(b)).unwrap_or(110);
            let mut music = build_default_music_payload(
                &title,
                &summary,
                &author_display_name,
                bpm,
                None,
                sh.genres.first().map(String::as_str),
                &language,
                user_id.0,
            );
            if let Some(album) = sh
                .album_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                music.album_title = album.to_owned();
            }
            if let Some(md) = content_md
                && let Some(track1) = music.tracks.first_mut()
            {
                let lyrics: Vec<SyncedLyricLine> = md
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .enumerate()
                    .map(|(i, line)| SyncedLyricLine {
                        timestamp_ms: (i as u32).saturating_mul(1500),
                        text: line.to_owned(),
                    })
                    .collect();
                if !lyrics.is_empty() {
                    track1.lyrics = lyrics;
                }
            }
            CreationPayload::Music(music)
        }
        CreationKind::Game => CreationPayload::Game(build_default_game_payload(
            &title,
            &summary,
            &author_display_name,
            GameCategory::Puzzle,
            GameEngineKind::GridPuzzle,
            &language,
        )),
        CreationKind::App => CreationPayload::App(AppStoreListingPayload {
            developer_name: author_display_name.clone(),
            version_string: "1.0.0".to_owned(),
            release_notes: "Initial release".to_owned(),
            category: sh
                .genres
                .first()
                .cloned()
                .unwrap_or_else(|| "Utilities".to_owned()),
            long_description: content_md.unwrap_or(&summary).to_owned(),
            screenshots: Vec::new(),
            size_label: "1.2 MB".to_owned(),
            price_label: "Free".to_owned(),
            permissions: Vec::new(),
            linked_miniapp: None,
            ui_schema_json: None,
        }),
    };

    Ok(CreateCreationRequest {
        kind: sh.kind,
        title,
        subtitle: sh.subtitle,
        summary,
        author_display_name,
        language,
        genres: sh.genres,
        tags: sh.tags,
        cover: CoverArtwork::default(),
        age_rating: "4+".to_owned(),
        visibility: sh.visibility,
        creator_bot_user_id: sh.creator_bot_user_id.filter(|&id| id > 0),
        creator_chat_id: sh.creator_chat_id.filter(|&id| id > 0),
        payload,
    })
}

fn authenticate_creation_reviewer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<UserId, Response> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_resp(
                StatusCode::UNAUTHORIZED,
                "missing_authorization",
                "Missing Authorization header",
            )
        })?;

    // Path (b): Admin Basic Auth against Ozone / PDS admin password
    if raw.len() >= 6 && raw[..6].eq_ignore_ascii_case("basic ") {
        let ozone_pwd = &state.atproto.ozone.config().admin_password;
        let pds_pwd = &state.atproto.pds.config().admin_password;
        if verify_admin_basic_auth(Some(raw), ozone_pwd).is_ok()
            || verify_admin_basic_auth(Some(raw), pds_pwd).is_ok()
        {
            return Ok(UserId(1));
        }
        return Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid admin Basic credentials",
        ));
    }

    // Path (a) & (c): Bearer token (legacy human admin OR Ozone moderator/admin JWT)
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_authorization",
                "Authorization must use Bearer or Basic scheme",
            )
        })?;

    if let Some(uid) =
        verify_legacy_human_session(&state.session_store, &state.session_manager, token)
    {
        if caller_is_admin(state, uid) {
            return Ok(uid);
        }
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin reviewer privilege required",
        ));
    }

    match state
        .atproto
        .ozone
        .authenticate_header(Some(raw), Some("tools.ozone.moderation.emitEvent"))
    {
        Ok(caller) => {
            if matches!(
                caller.role,
                Some(TeamRole::RoleAdmin | TeamRole::RoleModerator)
            ) {
                let mapped_uid = state
                    .db
                    .get_atproto_actor_link_by_did(caller.did.as_str())
                    .ok()
                    .flatten()
                    .and_then(|l| l.user_id)
                    .filter(|&id| id > 0)
                    .map(|id| UserId(id as u64))
                    .unwrap_or(UserId(1));
                Ok(mapped_uid)
            } else {
                Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Ozone moderator or admin privilege required",
                ))
            }
        }
        Err(bsky_ozone::OzoneError::Forbidden(msg)) => {
            Err(err_resp(StatusCode::FORBIDDEN, "forbidden", &msg))
        }
        Err(_) => Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "Invalid or expired authorization token",
        )),
    }
}

/// Normalizes and verifies optional `creator_bot_user_id` ownership before persisting a creation.
/// Blocks impersonating another user's registered bot, human accounts, or restricted system bots,
/// while preserving caller-owned registered bots, desktop-local bots, and the official default bot.
fn verify_creation_creator_bot_attribution(
    state: &AppState,
    caller_uid: UserId,
    raw_bot_id: Option<i64>,
) -> Result<Option<i64>, Response> {
    let Some(bot_id) = raw_bot_id.filter(|&id| id > 0) else {
        return Ok(None);
    };
    let caller_i64 = caller_uid.0 as i64;
    let is_admin = caller_is_admin(state, caller_uid);
    let is_official_default_bot =
        bot_id == crate::db::moments_store::OFFICIAL_DEFAULT_BOT_USER_ID;
    let actor_id = format!("bot:{bot_id}");

    if let Some(rec) = state
        .db
        .get_bot_by_user_id(bot_id)
        .map_err(map_telegram_err)?
    {
        if rec.owner_user_id != caller_i64 && !is_admin && !is_official_default_bot {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Caller does not own this creator_bot_user_id",
            ));
        }
        return Ok(Some(bot_id));
    }

    if let Some(inst) = state.fabushi_bots.get_by_user_id(bot_id) {
        if inst.settings().owner_user_id != caller_i64 && !is_admin && !is_official_default_bot {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Caller does not own this creator_bot_user_id",
            ));
        }
        return Ok(Some(bot_id));
    }

    let is_restricted_system_bot = bot_id == crate::db::miniapp_store::BOTFATHER_USER_ID as i64
        || ((777_000..778_000).contains(&bot_id) && !is_official_default_bot);
    if is_restricted_system_bot && !is_admin {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot attribute creation to an official system bot",
        ));
    }
    if state
        .db
        .get_user(UserId(bot_id as u64))
        .map_err(map_telegram_err)?
        .is_some_and(|u| !u.is_bot)
    {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "creator_bot_user_id belongs to a human account, not a bot",
        ));
    }
    if !is_official_default_bot {
        if let Some(existing_owner) = state
            .db
            .get_moment_actor_owner(&actor_id)
            .map_err(map_telegram_err)?
        {
            if existing_owner != caller_i64 && !is_admin {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "This bot actor is owned by another user",
                ));
            }
        }
    }
    Ok(Some(bot_id))
}

pub async fn creations_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let mut req = match parse_create_creation_request(&state, auth.user_id, &body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    req.creator_bot_user_id =
        match verify_creation_creator_bot_attribution(&state, auth.user_id, req.creator_bot_user_id)
        {
            Ok(verified) => verified,
            Err(resp) => return resp,
        };
    req.creator_chat_id = req.creator_chat_id.filter(|&id| id > 0);
    let now_ms = Utc::now().timestamp_millis();
    if req.kind == CreationKind::Music
        && let CreationPayload::Music(ref mut music) = req.payload
    {
        ensure_music_payload_playable_wav(
            &state,
            auth.user_id,
            &req.title,
            &req.summary,
            &req.author_display_name,
            &req.language,
            music,
            now_ms,
        )
        .await;
    }
    match state.db.create_user_creation(auth.user_id, &req, now_ms) {
        Ok(dto) => {
            emit_user_creation_changed(&state, &dto);
            (StatusCode::CREATED, Json(dto)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_list_my(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let kind = match parse_optional_kind(&params) {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let status = match parse_optional_status(&params, None) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let q = params.get("q").map(String::as_str);
    match state.db.list_my_creations(auth.user_id, kind, status, q) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn creations_sync(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let since_revision = match params.get("since_revision") {
        None => 0i64,
        Some(raw) if raw.trim().is_empty() => 0i64,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(v) if v >= 0 => v,
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_since_revision",
                    "since_revision must be a non-negative integer",
                );
            }
        },
    };
    match state.db.sync_my_creations(auth.user_id, since_revision) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn creations_review_queue(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = authenticate_creation_reviewer(&state, &headers) {
        return resp;
    }
    let status = match parse_optional_status(&params, Some(CreationReviewStatus::PendingReview)) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let kind = match parse_optional_kind(&params) {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    match state.db.list_creation_review_queue(status, kind) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn creations_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
) -> Response {
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .get_creation_for_caller(&creation_id, auth.user_id, is_admin)
    {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let mut req: UpdateCreationRequest = match parse_required_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = Utc::now().timestamp_millis();
    if let Some(CreationPayload::Music(ref mut music)) = req.payload {
        let needs_synth = music.tracks.iter().any(|t| {
            t.audio_media_file_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        });
        if needs_synth
            && let Ok(existing) =
                state
                    .db
                    .get_creation_for_caller(&creation_id, auth.user_id, false)
        {
            let rev_ok = req
                .expected_revision
                .is_none_or(|exp| exp == existing.cloud_revision);
            if existing.owner_user_id == auth.user_id.0 as i64
                && existing.kind == CreationKind::Music
                && existing.review_status != CreationReviewStatus::PendingReview
                && rev_ok
            {
                let title = req
                    .title
                    .as_deref()
                    .unwrap_or(existing.title.as_str())
                    .to_string();
                let summary = req
                    .summary
                    .as_deref()
                    .unwrap_or(existing.summary.as_str())
                    .to_string();
                let author = req
                    .author_display_name
                    .as_deref()
                    .unwrap_or(existing.author_display_name.as_str())
                    .to_string();
                let language = req
                    .language
                    .as_deref()
                    .unwrap_or(existing.language.as_str())
                    .to_string();
                ensure_music_payload_playable_wav(
                    &state,
                    auth.user_id,
                    &title,
                    &summary,
                    &author,
                    &language,
                    music,
                    now_ms,
                )
                .await;
            }
        }
    }
    match state
        .db
        .update_user_creation(&creation_id, auth.user_id, &req, now_ms)
    {
        Ok(dto) => {
            emit_user_creation_changed(&state, &dto);
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .soft_delete_creation(&creation_id, auth.user_id, now_ms)
    {
        Ok(res) => {
            on_creation_unpublished_or_deleted(&state, &creation_id).await;
            emit_user_creation_changed(&state, &res.creation);
            emit_public_catalog_changed(
                &state,
                &res.creation.creation_id,
                res.creation.kind,
                res.catalog_ws_action,
            );
            (StatusCode::OK, Json(res.creation)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

fn creation_kind_to_moderation_domain(kind: CreationKind) -> gpui_telegram_proto::ModerationContentDomain {
    match kind {
        CreationKind::Music => gpui_telegram_proto::ModerationContentDomain::Music,
        CreationKind::Book => gpui_telegram_proto::ModerationContentDomain::Book,
        CreationKind::Game => gpui_telegram_proto::ModerationContentDomain::Game,
        CreationKind::App => gpui_telegram_proto::ModerationContentDomain::MiniApp,
    }
}

pub(crate) fn build_creation_moderation_submission(
    dto: &UserCreationDto,
    visibility: gpui_telegram_proto::ContentVisibility,
) -> fabushi_harness::moderation::ModerationSubmission {
    let domain = creation_kind_to_moderation_domain(dto.kind);
    let payload_json = serde_json::to_string(&dto.payload).unwrap_or_else(|_| "{}".to_string());
    let payload_snippet: String = payload_json.chars().take(24_000).collect();
    let mut urls = Vec::new();
    if let CreationPayload::App(ref app) = dto.payload {
        if let Some(ref linked) = app.linked_miniapp {
            if let Some(ref wu) = linked.web_url {
                if !wu.trim().is_empty() {
                    urls.push(wu.trim().to_string());
                }
            }
        }
    }
    fabushi_harness::moderation::ModerationSubmission {
        domain,
        target_id: dto.creation_id.clone(),
        visibility,
        author_user_id: Some(dto.owner_user_id),
        title: dto.title.clone(),
        summary_or_body: if dto.subtitle.trim().is_empty() {
            dto.summary.clone()
        } else {
            format!("{}\n\n{}", dto.subtitle, dto.summary)
        },
        urls,
        artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
            name: format!("{}_payload.json", dto.kind.as_str()),
            content: payload_snippet,
        }],
        metadata_json: Some(json!({
            "kind": dto.kind.as_str(),
            "author_display_name": dto.author_display_name,
            "language": dto.language,
            "genres": dto.genres,
            "tags": dto.tags,
            "age_rating": dto.age_rating,
        })),
    }
}

pub async fn creations_submit_review(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: SubmitReviewRequest = match parse_optional_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let (candidate, target_vis) = match state
        .db
        .validate_creation_submission_candidate(&creation_id, auth.user_id, &req)
    {
        Ok(pair) => pair,
        Err(err) => return map_creation_err(err),
    };

    let submission = build_creation_moderation_submission(
        &candidate,
        gpui_telegram_proto::ContentVisibility::Public,
    );
    let now_ms = Utc::now().timestamp_millis();
    let run = match crate::routes::moderation::run_official_moderation_with_failover(
        &state,
        auth.user_id,
        "moderation_publish",
        fabushi_harness::moderation::ModerationMode::PublishReview,
        &submission,
        None,
        now_ms,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => return crate::routes::moderation::map_moderation_engine_error(err),
    };

    let _ = state.db.insert_content_moderation_audit(
        &crate::db::moderation_store::NewContentModerationAudit {
            domain: submission.domain,
            target_id: &submission.target_id,
            mode: fabushi_harness::moderation::ModerationMode::PublishReview.as_str(),
            actor_user_id: auth.user_id.0 as i64,
            billed_user_id: auth.user_id.0 as i64,
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            verdict: &run.verdict,
            input_tokens: run.input_tokens,
            output_tokens: run.output_tokens,
            created_at_ms: now_ms,
        },
    );

    if run.verdict.outcome != gpui_telegram_proto::ModerationOutcomeStatus::Approved {
        if let Ok(rejected_dto) = state.db.record_creation_ai_rejection(
            &creation_id,
            auth.user_id,
            &run.verdict,
            now_ms,
        ) {
            emit_user_creation_changed(&state, &rejected_dto);
        }
        let notif = fabushi_harness::moderation::build_publish_rejected_notification(
            &candidate.title,
            &run.verdict,
        );
        let _ = crate::routes::moderation::deliver_moderation_notification(
            &state,
            auth.user_id,
            &notif,
            None,
        )
        .await;
        let msg = if run.verdict.summary_zh.trim().is_empty() {
            run.verdict.summary_en.clone()
        } else {
            run.verdict.summary_zh.clone()
        };
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "moderation_rejected",
                "message": msg,
                "summary_zh": run.verdict.summary_zh,
                "summary_en": run.verdict.summary_en,
                "remediation_hints": run.verdict.remediation_hints,
                "verdict": run.verdict,
            })),
        )
            .into_response();
    }

    match state.db.publish_creation_with_ai_verdict(
        &creation_id,
        auth.user_id,
        target_vis,
        req.notes.as_deref(),
        &run.verdict,
        now_ms,
    ) {
        Ok(res) => {
            if res.creation.review_status == CreationReviewStatus::Published
                && res.creation.visibility == CreationVisibility::Public
            {
                if let Err(err) = on_creation_approved(&state, &res.creation).await {
                    tracing::warn!(
                        creation_id = %res.creation.creation_id,
                        error = %err,
                        "Failed publishing AI-approved creation to ATProto/Ozone"
                    );
                }
            }
            emit_user_creation_changed(&state, &res.creation);
            emit_public_catalog_changed(
                &state,
                &res.creation.creation_id,
                res.creation.kind,
                res.catalog_ws_action,
            );
            (
                StatusCode::OK,
                Json(SubmitReviewResponse {
                    creation: res.creation,
                    validation_errors: Vec::new(),
                    moderation_verdict: Some(run.verdict),
                }),
            )
                .into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_withdraw_review(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let _req: EmptyActionBody = match parse_optional_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .withdraw_creation_review(&creation_id, auth.user_id, now_ms)
    {
        Ok(dto) => {
            emit_user_creation_changed(&state, &dto);
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_unpublish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let _req: EmptyActionBody = match parse_optional_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .unpublish_creation(&creation_id, auth.user_id, is_admin, now_ms)
    {
        Ok(res) => {
            on_creation_unpublished_or_deleted(&state, &creation_id).await;
            emit_user_creation_changed(&state, &res.creation);
            emit_public_catalog_changed(
                &state,
                &res.creation.creation_id,
                res.creation.kind,
                res.catalog_ws_action,
            );
            (StatusCode::OK, Json(res.creation)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_audit_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
) -> Response {
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .list_creation_audit(&creation_id, auth.user_id, is_admin)
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn creations_review_decide(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let reviewer_uid = match authenticate_creation_reviewer(&state, &headers) {
        Ok(uid) => uid,
        Err(resp) => return resp,
    };
    let mut raw_val: Value = match parse_required_json(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(obj) = raw_val.as_object_mut()
        && !obj.contains_key("notes")
        && let Some(note_val) = obj.get("note").cloned()
    {
        obj.insert("notes".to_owned(), note_val);
    }
    let req: ReviewDecisionRequest = match serde_json::from_value(raw_val) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Malformed review decision payload: {e}"),
            );
        }
    };
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .review_creation_decision(&creation_id, reviewer_uid, &req, now_ms)
    {
        Ok(res) => {
            if res.creation.review_status == CreationReviewStatus::Published
                && res.creation.visibility == CreationVisibility::Public
            {
                if let Err(err) = on_creation_approved(&state, &res.creation).await {
                    tracing::warn!(
                        creation_id = %res.creation.creation_id,
                        error = %err,
                        "Failed publishing approved creation to ATProto/Ozone"
                    );
                }
            } else {
                on_creation_unpublished_or_deleted(&state, &creation_id).await;
            }
            emit_user_creation_changed(&state, &res.creation);
            emit_public_catalog_changed(
                &state,
                &res.creation.creation_id,
                res.creation.kind,
                res.catalog_ws_action,
            );
            (StatusCode::OK, Json(res.creation)).into_response()
        }
        Err(err) => map_creation_err(err),
    }
}

// ============================================================================
// Public Catalog, Verticals, App Store Merge, States, Reviews & Leaderboards
// ============================================================================

fn run_catalog_query(
    state: &AppState,
    forced_kind: Option<CreationKind>,
    params: &HashMap<String, String>,
) -> Response {
    let kind = match forced_kind {
        Some(k) => Some(k),
        None => match parse_optional_kind(params) {
            Ok(k) => k,
            Err(resp) => return resp,
        },
    };
    let sort = match parse_sort_mode(params) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let limit = match parse_clamped_limit(params, 24, 100) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let offset = match parse_clamped_offset(params) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let q = params.get("q").map(String::as_str);
    let genre = params.get("genre").map(String::as_str);
    let svc = PublicCatalogSearchService::new(state.db.clone());
    match svc.search_catalog(kind, q, genre, sort, limit, offset) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn catalog_search(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    run_catalog_query(&state, None, &params)
}

pub async fn catalog_books(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    run_catalog_query(&state, Some(CreationKind::Book), &params)
}

pub async fn catalog_music(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    run_catalog_query(&state, Some(CreationKind::Music), &params)
}

pub async fn catalog_games(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    run_catalog_query(&state, Some(CreationKind::Game), &params)
}

pub async fn catalog_appstore(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let sort = match parse_sort_mode(&params) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let limit = match parse_clamped_limit(&params, 24, 100) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let offset = match parse_clamped_offset(&params) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let q = params.get("q").map(String::as_str);
    let genre = params.get("genre").map(String::as_str);

    let svc = PublicCatalogSearchService::new(state.db.clone());
    let apps = match svc.search_catalog(Some(CreationKind::App), q, genre, sort, limit, offset) {
        Ok(r) => r.items,
        Err(err) => return map_telegram_err(err),
    };
    let cross_vertical = match svc.list_cross_vertical(q, genre, sort, limit.clamp(0, 24)) {
        Ok(items) => items,
        Err(err) => return map_telegram_err(err),
    };
    let mini_apps_raw = if q.is_some_and(|s| s.contains('\0')) {
        Vec::new()
    } else {
        match state.db.search_published_mini_apps(q.unwrap_or(""), genre) {
            Ok(rows) => rows,
            Err(err) => return map_telegram_err(err),
        }
    };
    let mini_apps: Vec<AppStoreMiniAppEntry> = mini_apps_raw
        .into_iter()
        .filter(|rec| rec.category != ADHOC_WEBAPP_CATEGORY)
        .take(limit)
        .map(|rec| AppStoreMiniAppEntry {
            deep_link: format!(
                "tg://resolve?domain={}&appname={}",
                rec.bot_username, rec.short_name
            ),
            bot_user_id: rec.bot_user_id,
            bot_username: rec.bot_username,
            short_name: rec.short_name,
            title: rec.title,
            description: rec.description,
            web_url: rec.web_url,
            icon_url: None,
        })
        .collect();

    let mut seen_featured = HashSet::new();
    let mut featured: Vec<PublicCatalogItemDto> = Vec::new();
    for item in apps.iter().chain(cross_vertical.iter()) {
        if seen_featured.insert(item.creation_id.clone()) {
            featured.push(item.clone());
            if featured.len() >= 10 {
                break;
            }
        }
    }

    (
        StatusCode::OK,
        Json(AppStoreCatalogResponse {
            featured,
            apps,
            mini_apps,
            cross_vertical,
        }),
    )
        .into_response()
}

pub async fn catalog_recommend(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let kind = match parse_optional_kind(&params) {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let limit = match parse_clamped_limit(&params, 10, 50) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let q = params.get("q").map(String::as_str);
    let genre = params.get("genre").map(String::as_str);
    let svc = PublicCatalogSearchService::new(state.db.clone());
    match svc.recommend(q, kind, genre, limit) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn catalog_my_states(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let kind = match parse_optional_kind(&params) {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    match state.db.list_user_creation_states(auth.user_id, kind) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

pub async fn catalog_upsert_state(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: UpsertCreationStateRequest = match parse_required_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .upsert_user_creation_state(&creation_id, auth.user_id, &req, now_ms)
    {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn catalog_upsert_review(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: CreateCreationReviewRequest = match parse_required_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .upsert_creation_review(&creation_id, auth.user_id, &req, now_ms)
    {
        Ok(dto) => (StatusCode::CREATED, Json(dto)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn catalog_list_reviews(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let limit = match parse_clamped_limit(&params, 50, 200) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let offset = match parse_clamped_offset(&params) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    match state.db.list_creation_reviews(&creation_id, limit, offset) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn catalog_submit_score(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: SubmitGameScoreRequest = match parse_required_json(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .submit_creation_game_score(&creation_id, auth.user_id, &req, now_ms)
    {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

pub async fn catalog_leaderboard(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(creation_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let limit = match parse_clamped_limit(&params, 50, 200) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    match state.db.get_creation_game_leaderboard(&creation_id, limit) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_creation_err(err),
    }
}

#[cfg(test)]
mod music_synth_tests {
    use super::*;
    use crate::config::ServerConfig;
    use crate::db::schema::UserRecord;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::{post, put};
    use gpui_telegram_proto::creations::MusicTrack;
    use tower::ServiceExt;

    fn test_state() -> Arc<AppState> {
        let mut cfg = ServerConfig::default();
        cfg.rate_limit_rps = 0;
        cfg.rate_limit_burst = 0;
        Arc::new(AppState::new(cfg))
    }

    fn seed_user(state: &AppState, user_id: u64, username: &str, first_name: &str) -> String {
        let now_ms = Utc::now().timestamp_millis();
        state
            .db
            .create_user(&UserRecord {
                user_id: UserId(user_id),
                username: Some(username.to_string()),
                phone: None,
                first_name: first_name.to_string(),
                last_name: None,
                bio: None,
                password_hash: Some("hash".to_string()),
                is_bot: false,
                is_verified: true,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .expect("seed user");
        let (_, token) = state
            .session_store
            .issue_session(user_id, "test-dev", "gpui_desktop", "2.8.0", 1, 3600)
            .expect("issue session");
        token
    }

    async fn read_json<T: DeserializeOwned>(resp: Response) -> T {
        let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("parse json response")
    }

    #[tokio::test]
    async fn creations_create_and_update_auto_synthesize_music_wav_and_preserve_review_fsm() {
        let state = test_state();
        let token = seed_user(&state, 8401, "composer", "Aria Composer");
        let app = Router::new()
            .route("/api/v1/creations", post(creations_create))
            .route("/api/v1/creations/{id}", put(creations_update))
            .route(
                "/api/v1/creations/{id}/submit-review",
                post(creations_submit_review),
            )
            .with_state(Arc::clone(&state));

        // 1. Shorthand Music creation synthesizes real RIFF/WAVE bytes into CAS & media_files.
        let shorthand_body = serde_json::to_vec(&json!({
            "kind": "music",
            "title": "Midnight Harbor",
            "summary": "Warm lo-fi piano over harbor waves",
            "genres": ["Lo-Fi"],
            "bpm": 96,
            "album_title": "Harbor Tapes",
            "content_markdown": "City lights shimmer on the tide\nSoft piano guides us home"
        }))
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/creations")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(shorthand_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created: UserCreationDto = read_json(resp).await;
        assert_eq!(created.review_status, CreationReviewStatus::Draft);
        let CreationPayload::Music(ref music) = created.payload else {
            panic!("expected Music payload");
        };
        assert_eq!(music.album_title, "Harbor Tapes");
        assert_eq!(music.tracks.len(), 1);
        assert_eq!(music.tracks[0].lyrics.len(), 2);
        let media_id_1 = music.tracks[0]
            .audio_media_file_id
            .clone()
            .expect("synthesized audio_media_file_id must be attached");
        assert!(!music.tracks[0].waveform_5bit.is_empty());

        let wav_bytes = state
            .cas
            .read_blob(&media_id_1)
            .await
            .expect("WAV blob must exist in CAS");
        assert!(wav_bytes.len() > 44);
        assert_eq!(&wav_bytes[0..4], b"RIFF");
        assert_eq!(&wav_bytes[8..12], b"WAVE");
        assert!(
            state
                .db
                .get_media_file(&media_id_1)
                .expect("query media_files")
                .is_some()
        );

        // 2. Updating Music creation with a new sparse track synthesizes track 2 while keeping track 1.
        let mut updated_music = music.clone();
        updated_music.tracks.push(MusicTrack {
            track_id: "trk_2".to_string(),
            track_number: 2,
            title: "Dawn Departure".to_string(),
            duration_secs: 6,
            bpm: 108,
            musical_key: String::new(),
            instruments: Vec::new(),
            melody_notes: Vec::new(),
            chord_progression: Vec::new(),
            lyrics: Vec::new(),
            audio_media_file_id: None,
            waveform_5bit: Vec::new(),
        });
        let update_body = serde_json::to_vec(&UpdateCreationRequest {
            title: None,
            subtitle: None,
            summary: None,
            author_display_name: None,
            language: None,
            genres: None,
            tags: None,
            cover: None,
            age_rating: None,
            visibility: None,
            payload: Some(CreationPayload::Music(updated_music)),
            expected_revision: Some(created.cloud_revision),
        })
        .unwrap();
        let upd_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/v1/creations/{}", created.creation_id))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(update_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upd_resp.status(), StatusCode::OK);
        let updated_dto: UserCreationDto = read_json(upd_resp).await;
        let CreationPayload::Music(ref upd_music) = updated_dto.payload else {
            panic!("expected updated Music payload");
        };
        assert_eq!(upd_music.tracks.len(), 2);
        assert_eq!(
            upd_music.tracks[0].audio_media_file_id.as_deref(),
            Some(media_id_1.as_str())
        );
        let media_id_2 = upd_music.tracks[1]
            .audio_media_file_id
            .clone()
            .expect("second track must auto-synthesize WAV");
        assert_ne!(media_id_1, media_id_2);
        assert!(!upd_music.tracks[1].melody_notes.is_empty());

        // 3. Submit for review executes official AI moderation and auto-publishes immediately.
        let sub_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/creations/{}/submit-review",
                        created.creation_id
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sub_resp.status(), StatusCode::OK);
        let sub_dto: SubmitReviewResponse = read_json(sub_resp).await;
        assert_eq!(
            sub_dto.creation.review_status,
            CreationReviewStatus::Published
        );
        assert!(sub_dto.moderation_verdict.is_some());
    }

    #[tokio::test]
    async fn creations_preserve_owned_bot_attribution_in_catalog_and_block_spoofing() {
        let state = test_state();
        let alice_token = seed_user(&state, 8501, "alice_owner", "Alice");
        let bob_token = seed_user(&state, 8502, "bob_other", "Bob");

        // Register a Bot owned strictly by Alice via the canonical registry helper.
        let alice_bot = state
            .db
            .create_registered_bot(
                8501,
                "shiyi_bot",
                "十一",
                "Music & game bot",
                "Bot 11",
                "",
                "",
                "",
                "[]",
                false,
                false,
            )
            .expect("seed registered bot");
        let bot_id = alice_bot.bot_user_id;

        let app = Router::new()
            .route("/api/v1/creations", post(creations_create))
            .route(
                "/api/v1/creations/{id}/submit-review",
                post(creations_submit_review),
            )
            .route("/api/v1/catalog/search", axum::routing::get(catalog_search))
            .with_state(Arc::clone(&state));

        // 1. Bob attempting to attribute a creation to Alice's bot MUST fail closed with 403.
        let spoof_body = serde_json::to_vec(&json!({
            "kind": "music",
            "title": "Spoofed Track",
            "summary": "Unauthorized bot attribution attempt",
            "creator_bot_user_id": bot_id,
            "bpm": 96
        }))
        .unwrap();
        let spoof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/creations")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(spoof_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spoof_resp.status(), StatusCode::FORBIDDEN);

        // 2. Attributing a creation to a human user ID as creator_bot_user_id MUST also fail closed.
        let human_spoof_body = serde_json::to_vec(&json!({
            "kind": "music",
            "title": "Human Spoof Track",
            "summary": "Human ID masquerading as bot",
            "creator_bot_user_id": 8502,
            "bpm": 96
        }))
        .unwrap();
        let human_spoof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/creations")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(human_spoof_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(human_spoof_resp.status(), StatusCode::FORBIDDEN);

        // 3. Alice creating Music attributed to her owned bot succeeds and publishes to
        //    public catalog with `creator_bot_user_id` preserved on PublicCatalogItemDto.
        let create_body = serde_json::to_vec(&json!({
            "kind": "music",
            "title": "晚风替我留盏灯",
            "summary": "Gentle night acoustic ballad by bot 11",
            "creator_bot_user_id": bot_id,
            "creator_chat_id": 99_851,
            "bpm": 92
        }))
        .unwrap();
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/creations")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(create_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created: UserCreationDto = read_json(create_resp).await;
        assert_eq!(created.creator_bot_user_id, Some(bot_id));
        assert_eq!(created.creator_chat_id, Some(99_851));

        let pub_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/creations/{}/submit-review",
                        created.creation_id
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pub_resp.status(), StatusCode::OK);

        let search_resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/catalog/search?kind=music")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(search_resp.status(), StatusCode::OK);
        let catalog: gpui_telegram_proto::CatalogQueryResponse = read_json(search_resp).await;
        let found = catalog
            .items
            .iter()
            .find(|it| it.creation_id == created.creation_id)
            .expect("published music must appear in public catalog");
        assert_eq!(found.creator_bot_user_id, Some(bot_id));
        assert_eq!(found.creator_chat_id, Some(99_851));
    }
}
