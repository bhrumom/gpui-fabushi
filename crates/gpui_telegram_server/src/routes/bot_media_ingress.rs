//! Server-side inbound media & voice staging + automatic speech-to-text pipeline
//! for AI bot turns dispatched from HTTP `POST /messages` and WebSocket `SendMessage`.
//!
//! Ensures server-hosted bots (including public/companion bots like `@fabushi_bot`,
//! Android/CLI/WebSocket voice senders, and group chats) never receive a bare
//! `"[Voice message]"` placeholder without the real audio file or transcript.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use gpui_telegram_agent::hermes::HermesImageAttachment;
use gpui_telegram_agent::hermes::providers::ProviderRouter;
use gpui_telegram_agent::hermes::tools_web_media::transcribe_audio_bytes_with_router;
use gpui_telegram_core::types::{ChatId, MsgId, UserId};
use gpui_telegram_proto::message::MessageContent;
use crate::search::schema::SearchDocument;
use crate::server::AppState;

const MAX_SERVER_STAGED_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;
const MAX_SERVER_STT_AUDIO_BYTES: usize = 25 * 1024 * 1024;
const MAX_SERVER_VISION_IMAGE_BYTES: usize = 6 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct PreparedServerBotMedia {
    pub effective_prompt: String,
    pub images: Vec<HermesImageAttachment>,
    pub has_voice_or_audio: bool,
    pub has_staged_files: bool,
    pub transcript: Option<String>,
}

struct InboundMediaDescriptor {
    kind: &'static str,
    file_id: String,
    file_name_hint: Option<String>,
    mime_hint: String,
    size_hint: u64,
    duration_secs: Option<u32>,
    caption: Option<String>,
    existing_transcript: Option<String>,
}

pub(crate) fn sanitize_server_attachment_filename(raw: &str, fallback_ext: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(raw)
        .trim();
    let mut cleaned = String::with_capacity(base.len().min(160));
    for ch in base.chars() {
        if ch == '/'
            || ch == '\\'
            || ch == ':'
            || ch == '\0'
            || ch.is_control()
            || matches!(ch, '<' | '>' | '"' | '|' | '?' | '*')
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let cleaned = cleaned.replace("..", "_");
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if cleaned.is_empty() {
        return format!("attachment.{fallback_ext}");
    }
    if cleaned.chars().count() <= 160 {
        return cleaned.to_string();
    }
    if let Some(dot_idx) = cleaned.rfind('.') {
        let ext = &cleaned[dot_idx..];
        let ext_chars = ext.chars().count();
        if ext_chars <= 20 && dot_idx > 0 {
            let stem_keep = 160usize.saturating_sub(ext_chars);
            let stem: String = cleaned[..dot_idx].chars().take(stem_keep).collect();
            if !stem.is_empty() {
                return format!("{stem}{ext}");
            }
        }
    }
    cleaned.chars().take(160).collect()
}

fn format_size_human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn extension_for_mime(mime: &str, kind: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/webm" => "webm",
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        _ => match kind {
            "voice" => "wav",
            "audio" => "mp3",
            "photo" => "png",
            "video" => "mp4",
            _ => "bin",
        },
    }
}

fn extract_media_descriptor(content: &MessageContent) -> Option<InboundMediaDescriptor> {
    match content {
        MessageContent::Voice(v) => Some(InboundMediaDescriptor {
            kind: "voice",
            file_id: v.file_id.clone(),
            file_name_hint: None,
            mime_hint: if v.mime_type.trim().is_empty() {
                "audio/wav".to_string()
            } else {
                v.mime_type.clone()
            },
            size_hint: v.size_bytes,
            duration_secs: Some(v.duration_seconds.max(1)),
            caption: None,
            existing_transcript: v
                .transcript
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        }),
        MessageContent::Audio {
            file_id,
            duration,
            title,
            caption,
            ..
        } => Some(InboundMediaDescriptor {
            kind: "audio",
            file_id: file_id.clone(),
            file_name_hint: title.clone(),
            mime_hint: "audio/mpeg".to_string(),
            size_hint: 0,
            duration_secs: (*duration > 0).then_some(*duration),
            caption: caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            existing_transcript: None,
        }),
        MessageContent::Photo {
            file_id, caption, ..
        } => Some(InboundMediaDescriptor {
            kind: "photo",
            file_id: file_id.clone(),
            file_name_hint: None,
            mime_hint: "image/png".to_string(),
            size_hint: 0,
            duration_secs: None,
            caption: caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            existing_transcript: None,
        }),
        MessageContent::Video {
            file_id,
            duration,
            caption,
            ..
        } => Some(InboundMediaDescriptor {
            kind: "video",
            file_id: file_id.clone(),
            file_name_hint: None,
            mime_hint: "video/mp4".to_string(),
            size_hint: 0,
            duration_secs: (*duration > 0).then_some(*duration),
            caption: caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            existing_transcript: None,
        }),
        MessageContent::Document {
            file_id,
            file_name,
            mime_type,
            size_bytes,
            caption,
        } => Some(InboundMediaDescriptor {
            kind: "document",
            file_id: file_id.clone(),
            file_name_hint: Some(file_name.clone()),
            mime_hint: mime_type.clone(),
            size_hint: *size_bytes,
            duration_secs: None,
            caption: caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            existing_transcript: None,
        }),
        MessageContent::Media(m) => {
            let mime_lower = m.mime_type.to_ascii_lowercase();
            let kind = if mime_lower.starts_with("image/") {
                "photo"
            } else if mime_lower.starts_with("audio/") {
                "audio"
            } else if mime_lower.starts_with("video/") {
                "video"
            } else {
                "document"
            };
            Some(InboundMediaDescriptor {
                kind,
                file_id: m.file_id.clone(),
                file_name_hint: m.file_name.clone(),
                mime_hint: m.mime_type.clone(),
                size_hint: m.size_bytes,
                duration_secs: m.duration_seconds,
                caption: m
                    .caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                existing_transcript: None,
            })
        }
        _ => None,
    }
}

fn resolve_server_media_blob(
    state: &AppState,
    file_id: &str,
) -> Option<(PathBuf, Option<String>, Option<String>, u64)> {
    let fid = file_id.trim();
    if fid.is_empty() {
        return None;
    }
    if let Ok(Some((meta, _, _))) = state.db.get_media_file(fid) {
        if let Some(cas_path) = state.cas.resolve_cas_path(&meta.sha256) {
            return Some((
                cas_path,
                (!meta.filename.trim().is_empty()).then_some(meta.filename),
                (!meta.mime_type.trim().is_empty()).then_some(meta.mime_type),
                meta.size_bytes,
            ));
        }
    }
    if let Some(cas_path) = state.cas.resolve_cas_path(fid) {
        let len = fs::metadata(&cas_path).map(|m| m.len()).unwrap_or(0);
        return Some((cas_path, None, None, len));
    }
    None
}

/// Resolves inbound media (voice, audio, photo, video, document) from server CAS,
/// stages it inside the target bot's confined workspace directory, performs real
/// server-side STT on voice notes lacking a transcript, and returns an enriched
/// prompt plus multimodal image attachments.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_server_bot_turn_media(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    inbound_msg_id: Option<MsgId>,
    inbound_content: Option<&MessageContent>,
    bot_workspace_root: &Path,
    user_router: &ProviderRouter,
    core_router: &ProviderRouter,
    base_prompt: &str,
) -> PreparedServerBotMedia {
    let loaded_from_db = if inbound_content.is_none() {
        inbound_msg_id.and_then(|mid| {
            state
                .db
                .get_message(chat_id, mid)
                .ok()
                .flatten()
                .and_then(|rec| {
                    crate::messaging::pipeline::MessagePipeline::record_to_item(&rec)
                        .ok()
                        .map(|item| item.content)
                })
        })
    } else {
        None
    };

    let Some(content_ref) = inbound_content.or(loaded_from_db.as_ref()) else {
        return PreparedServerBotMedia {
            effective_prompt: base_prompt.to_string(),
            images: Vec::new(),
            has_voice_or_audio: false,
            has_staged_files: false,
            transcript: None,
        };
    };

    let Some(desc) = extract_media_descriptor(content_ref) else {
        return PreparedServerBotMedia {
            effective_prompt: base_prompt.to_string(),
            images: Vec::new(),
            has_voice_or_audio: false,
            has_staged_files: false,
            transcript: None,
        };
    };

    let msg_tag = inbound_msg_id
        .map(|m| m.0.max(0) as u64)
        .filter(|&id| id > 0)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis().max(0) as u64);

    let mut staged_rel_path: Option<String> = None;
    let mut staged_abs_path: Option<PathBuf> = None;
    let mut effective_mime = desc.mime_hint.clone();
    let mut effective_size = desc.size_hint;
    let mut effective_name = desc.file_name_hint.clone().unwrap_or_default();
    let mut images: Vec<HermesImageAttachment> = Vec::new();
    let mut audio_bytes_for_stt: Option<Vec<u8>> = None;

    if let Some((cas_path, db_name, db_mime, db_size)) =
        resolve_server_media_blob(state, &desc.file_id)
    {
        if let Some(m) = db_mime {
            if !m.trim().is_empty() {
                effective_mime = m;
            }
        }
        let disk_len = fs::metadata(&cas_path)
            .map(|m| m.len())
            .unwrap_or(db_size.max(desc.size_hint));
        effective_size = disk_len;
        let fallback_ext = extension_for_mime(&effective_mime, desc.kind);
        let raw_name = if !effective_name.trim().is_empty() {
            effective_name.clone()
        } else if let Some(n) = db_name {
            n
        } else {
            format!("{}_{}.{}", desc.kind, msg_tag, fallback_ext)
        };
        let mut safe_name = sanitize_server_attachment_filename(&raw_name, fallback_ext);
        if Path::new(&safe_name).extension().is_none() {
            safe_name = format!("{safe_name}.{fallback_ext}");
        }
        effective_name = safe_name.clone();

        if disk_len > 0 && disk_len <= MAX_SERVER_STAGED_ATTACHMENT_BYTES {
            let effective_ws_root = match std::env::current_dir() {
                Ok(cwd) if cwd == bot_workspace_root => {
                    state.harness.user_workspace_root(sender_id)
                }
                _ => bot_workspace_root.to_path_buf(),
            };
            let rel_dir = format!("attachments/chat_{}/msg_{}", chat_id.0, msg_tag);
            let dest_dir = effective_ws_root.join(&rel_dir);
            if fs::create_dir_all(&dest_dir).is_ok() {
                let dest_path = dest_dir.join(&safe_name);
                if fs::copy(&cas_path, &dest_path).is_ok() {
                    let canonical = fs::canonicalize(&dest_path).unwrap_or(dest_path);
                    staged_rel_path = Some(format!("{rel_dir}/{safe_name}"));
                    staged_abs_path = Some(canonical.clone());

                    if desc.kind == "photo" && disk_len as usize <= MAX_SERVER_VISION_IMAGE_BYTES {
                        if let Ok(raw_img) = fs::read(&canonical) {
                            if !raw_img.is_empty() {
                                images.push(HermesImageAttachment {
                                    mime_type: effective_mime.clone(),
                                    data_base64: base64::engine::general_purpose::STANDARD
                                        .encode(&raw_img),
                                    filename: Some(safe_name.clone()),
                                });
                            }
                        }
                    } else if matches!(desc.kind, "voice" | "audio")
                        && disk_len as usize <= MAX_SERVER_STT_AUDIO_BYTES
                    {
                        if let Ok(raw_audio) = fs::read(&canonical) {
                            if !raw_audio.is_empty() {
                                audio_bytes_for_stt = Some(raw_audio);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut transcript = desc.existing_transcript.clone();
    let mut newly_transcribed = false;
    if transcript.is_none() && desc.kind == "voice" {
        if let Some(ref audio_bytes) = audio_bytes_for_stt {
            let http_client = user_router.http_client();
            let first = transcribe_audio_bytes_with_router(
                &http_client,
                Some(user_router),
                audio_bytes,
                &effective_name,
                &effective_mime,
                "auto",
                "auto",
            )
            .await;
            match first {
                Ok(res) => {
                    transcript = Some(res.text);
                    newly_transcribed = true;
                }
                Err(_) => {
                    if let Ok(res) = transcribe_audio_bytes_with_router(
                        &http_client,
                        Some(core_router),
                        audio_bytes,
                        &effective_name,
                        &effective_mime,
                        "auto",
                        "auto",
                    )
                    .await
                    {
                        transcript = Some(res.text);
                        newly_transcribed = true;
                    }
                }
            }
        }
    }

    // Persist newly transcribed voice text into DB content_json & search index so
    // `search_messages`, history hydration, and subsequent turns see the spoken content.
    if newly_transcribed {
        if let (Some(text), Some(mid), MessageContent::Voice(orig_voice)) =
            (&transcript, inbound_msg_id, content_ref)
        {
            let mut updated_voice = orig_voice.clone();
            updated_voice.transcript = Some(text.clone());
            let updated_content = MessageContent::Voice(updated_voice);
            if let Ok(content_json) = serde_json::to_string(&updated_content) {
                let _ = state
                    .db
                    .update_message_content_json(chat_id, mid, &content_json);
            }
            let preview = crate::server::extract_message_content_text(&updated_content);
            let now_ms = chrono::Utc::now().timestamp_millis();
            state
                .search_indexer
                .index_message_nonblocking(SearchDocument::new(
                    mid.0.to_string(),
                    chat_id.0.to_string(),
                    sender_id.0.to_string(),
                    now_ms,
                    preview.clone(),
                    Some("voice".to_string()),
                ));
            state.search_indexer.commit_nonblocking();
            let hm_doc_id = format!("{}:{}", chat_id.0, mid.0);
            state.hybrid_memory.index_message_or_file(
                &hm_doc_id,
                chat_id.0,
                "message",
                &preview,
                vec![],
            );
        }
    }

    let has_voice_or_audio = matches!(desc.kind, "voice" | "audio");
    let has_staged_files = staged_rel_path.is_some();

    let mut prompt = match desc.kind {
        "voice" => {
            let dur = desc.duration_secs.unwrap_or(1);
            if let Some(ref t) = transcript {
                format!("[语音消息 ({dur}s) · 自动转写内容]\n{t}")
            } else if let Some(ref rel) = staged_rel_path {
                format!(
                    "用户发送了一条 {dur} 秒的语音消息，音频文件已保存到你的工作区 `{rel}`。\
                     请先调用 `speech_to_text` 工具（传入 `audio_path: \"{rel}\"` 和 `language: \"auto\"`）转写语音内容，然后直接根据转写结果回复用户。\
                     若 `speech_to_text` 返回未配置可用的 STT 提供商，请如实说明语音文件已收到，并提示用户在设置中开启语音识别或配置支持音频识别的 AI/STT 提供商。"
                )
            } else {
                base_prompt.to_string()
            }
        }
        "audio" => match desc.caption {
            Some(ref cap) => cap.clone(),
            None => "请查看或转写我刚刚发送的音频文件并回复我。".to_string(),
        },
        "photo" => match desc.caption {
            Some(ref cap) => cap.clone(),
            None => "请查看并分析我刚刚发送的图片。".to_string(),
        },
        "video" => match desc.caption {
            Some(ref cap) => cap.clone(),
            None => "请查看并分析我刚刚发送的视频文件。".to_string(),
        },
        _ => match desc.caption {
            Some(ref cap) => cap.clone(),
            None => "请查看并分析我刚刚发送的文件附件。".to_string(),
        },
    };

    if let (Some(rel), Some(abs)) = (staged_rel_path, staged_abs_path) {
        let dur_str = desc
            .duration_secs
            .filter(|&d| d > 0)
            .map(|d| format!(", duration={d}s"))
            .unwrap_or_default();
        prompt.push_str("\n\n[User Attached Files — Saved in Your Workspace]\n");
        prompt.push_str(&format!(
            "1. name=\"{}\" | kind={} | mime={} | size={} ({} bytes){}, file_id={}\n   workspace_relative_path: {}\n   workspace_absolute_path: {}\n",
            effective_name,
            desc.kind,
            effective_mime,
            format_size_human(effective_size),
            effective_size,
            dur_str,
            desc.file_id,
            rel,
            abs.display(),
        ));
        if desc.kind == "voice" {
            if transcript.is_some() {
                prompt.push_str(
                    "提示：以上已是该语音消息的真实自动转写内容，请直接根据转写内容理解并回复用户（无需让用户重新打字）；原始音频已保存在上述工作区路径供需要时核对。\n",
                );
            } else {
                prompt.push_str(
                    "提示：请调用 `speech_to_text` 工具并传入上述 `workspace_relative_path` 作为 `audio_path`、`language: \"auto\"` 进行转写，然后直接回复用户。\n",
                );
            }
        } else if desc.kind == "audio" {
            prompt.push_str(
                "提示：用户发送了音频附件，已保存在上述工作区路径，可通过 `speech_to_text` 转写或通过文件工具检查。\n",
            );
        } else if desc.kind != "photo" {
            prompt.push_str(
                "提示：上述附件已真实保存到你的工作区内，可直接通过 `read_file`、`search_files`、`terminal` 或 `execute_code` 读取或解压检查。\n",
            );
        }
    }

    PreparedServerBotMedia {
        effective_prompt: prompt,
        images,
        has_voice_or_audio,
        has_staged_files,
        transcript,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServerConfig;
    use crate::db::schema::{ChatRecord, UserRecord};
    use crate::db::social_store::MediaMetadataDto;
    use gpui_telegram_agent::hermes::providers::ProviderConfig;
    use gpui_telegram_agent::hermes::tools_web_media::synthesize_speech_wav;
    use gpui_telegram_core::types::PeerId;
    use gpui_telegram_proto::message::{MessageItem, VoiceItem};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use tempfile::TempDir;

    fn make_test_state(dir: &TempDir) -> Arc<AppState> {
        let mut cfg = ServerConfig::default();
        cfg.database_url = dir.path().join("voice_ingress.db").display().to_string();
        cfg.media_storage_path = dir.path().join("media").display().to_string();
        cfg.allow_deterministic_bot_fallback = true;
        Arc::new(AppState::try_new(cfg).expect("AppState::try_new"))
    }

    fn seed_test_user_and_chat(state: &AppState, user_id: UserId, chat_id: ChatId) {
        let now = chrono::Utc::now().timestamp_millis();
        state
            .db
            .create_user(&UserRecord {
                user_id,
                username: Some(format!("voice_user_{}", user_id.0)),
                phone: None,
                first_name: "VoiceTester".to_string(),
                last_name: None,
                bio: None,
                password_hash: None,
                is_bot: false,
                is_verified: false,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 0,
                created_at_ms: now,
                updated_at_ms: now,
            })
            .expect("create test user");
        state
            .db
            .create_chat(&ChatRecord {
                chat_id,
                chat_type: 0,
                peer_type: 0,
                title: "Voice Bot Chat".to_string(),
                username: None,
                about: None,
                creator_id: user_id,
                is_forum: false,
                flags: 0,
                photo_file_id: None,
                slowmode_seconds: 0,
                linked_chat_id: None,
                pinned_message_id: None,
                pts: 0,
                last_message_id: MsgId(0),
                last_message_date_ms: now,
                unread_count: 0,
                account_generation: 0,
                created_at_ms: now,
                updated_at_ms: now,
            })
            .expect("create test chat");
    }

    #[tokio::test]
    async fn test_prepare_server_bot_turn_media_stages_voice_transcribes_and_persists_db() {
        let dir = TempDir::new().expect("tempdir");
        let state = make_test_state(&dir);
        let bot_ws = dir.path().join("bot_workspace");
        fs::create_dir_all(&bot_ws).expect("bot workspace dir");

        let chat_id = ChatId(9101);
        let sender_id = UserId(2001);
        seed_test_user_and_chat(&state, sender_id, chat_id);
        let (wav_bytes, _, _) = synthesize_speech_wav("voice ingress test", 16_000).expect("wav");
        let sha256 = state
            .cas
            .store_blob_sync(&wav_bytes)
            .expect("store wav in CAS");
        let file_id = "fid_voice_ingress_1".to_string();
        state
            .db
            .save_media_file(
                &MediaMetadataDto {
                    media_id: file_id.clone(),
                    filename: "voice_note.wav".to_string(),
                    mime_type: "audio/wav".to_string(),
                    size_bytes: wav_bytes.len() as u64,
                    sha256,
                    width: None,
                    height: None,
                    duration_seconds: Some(4),
                    waveform: Some(vec![2, 10, 22, 15]),
                    thumbnail_data_url: None,
                    is_voice: true,
                    is_video_note: false,
                    created_at_ms: chrono::Utc::now().timestamp_millis(),
                },
                sender_id,
                Some(chat_id),
            )
            .expect("save media metadata");

        let voice_content = MessageContent::Voice(VoiceItem {
            file_id: file_id.clone(),
            duration_seconds: 4,
            waveform: vec![2, 10, 22, 15],
            mime_type: "audio/wav".to_string(),
            size_bytes: wav_bytes.len() as u64,
            transcript: None,
        });
        let msg_item = MessageItem::new(
            MsgId(0),
            chat_id,
            sender_id,
            PeerId::Chat(chat_id),
            voice_content,
        );
        let pts = state
            .message_pipeline
            .process_incoming_message_strict(msg_item)
            .expect("persist voice message");
        let msg_id = match pts.event {
            gpui_telegram_proto::sync::UpdateEvent::NewMessage(m) => m.id,
            other => panic!("expected NewMessage, got {other:?}"),
        };

        // Start mock Gemini multimodal HTTP endpoint returning transcribed Chinese speech.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gemini");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end: Option<usize> = None;
                let mut content_len: usize = 0;
                loop {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&buf[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let body = serde_json::json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{"text": "请帮我总结今天的法布施计划"}]
                        },
                        "finishReason": "STOP"
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let router = ProviderRouter::new();
        router.set_allow_local_fallback(false);
        router.register_provider(ProviderConfig::gemini(
            "mock_gemini_server_stt",
            "Mock Gemini",
            format!("http://{addr}/v1beta"),
            "gemini-2.5-flash",
            "test-key",
        ));
        router
            .set_active("mock_gemini_server_stt", Some("gemini-2.5-flash"))
            .expect("activate");

        // Notice inbound_content is None -> forces DB lookup (same path as WebSocket dispatch).
        let prep = prepare_server_bot_turn_media(
            &state,
            chat_id,
            sender_id,
            Some(msg_id),
            None,
            &bot_ws,
            &router,
            &router,
            "[Voice message]",
        )
        .await;

        assert!(prep.has_voice_or_audio);
        assert!(prep.has_staged_files);
        assert_eq!(
            prep.transcript.as_deref(),
            Some("请帮我总结今天的法布施计划")
        );
        assert!(
            prep.effective_prompt.contains("请帮我总结今天的法布施计划"),
            "bot prompt must contain transcribed speech: {}",
            prep.effective_prompt
        );
        assert!(
            prep.effective_prompt
                .contains("[User Attached Files — Saved in Your Workspace]"),
            "bot prompt must include staged attachment metadata"
        );

        let staged_file = bot_ws
            .join(format!("attachments/chat_{}/msg_{}", chat_id.0, msg_id.0))
            .join("voice_note.wav");
        assert!(staged_file.is_file(), "staged WAV must exist on disk");
        assert_eq!(fs::read(&staged_file).unwrap(), wav_bytes);

        let reloaded = state
            .db
            .get_message(chat_id, msg_id)
            .expect("get_message")
            .expect("message exists");
        let item = crate::messaging::pipeline::MessagePipeline::record_to_item(&reloaded)
            .expect("decode updated message");
        match &item.content {
            MessageContent::Voice(v) => {
                assert_eq!(
                    v.transcript.as_deref(),
                    Some("请帮我总结今天的法布施计划"),
                    "DB content_json must persist newly transcribed voice text"
                );
            }
            other => panic!("expected Voice content, got {other:?}"),
        }
        assert!(
            crate::server::extract_message_content_text(&item.content)
                .contains("请帮我总结今天的法布施计划")
        );
    }

    #[tokio::test]
    async fn test_prepare_server_bot_turn_media_reuses_client_transcript_and_guides_when_unconfigured() {
        let dir = TempDir::new().expect("tempdir");
        let state = make_test_state(&dir);
        let bot_ws = dir.path().join("bot_workspace");
        fs::create_dir_all(&bot_ws).expect("bot workspace dir");

        let chat_id = ChatId(9102);
        let sender_id = UserId(2002);
        seed_test_user_and_chat(&state, sender_id, chat_id);
        let (wav_bytes, _, _) =
            synthesize_speech_wav("client transcript test", 16_000).expect("wav");
        let sha256 = state
            .cas
            .store_blob_sync(&wav_bytes)
            .expect("store wav in CAS");
        let file_id = "fid_voice_ingress_2".to_string();
        state
            .db
            .save_media_file(
                &MediaMetadataDto {
                    media_id: file_id.clone(),
                    filename: "voice.wav".to_string(),
                    mime_type: "audio/wav".to_string(),
                    size_bytes: wav_bytes.len() as u64,
                    sha256,
                    width: None,
                    height: None,
                    duration_seconds: Some(3),
                    waveform: Some(vec![4, 12]),
                    thumbnail_data_url: None,
                    is_voice: true,
                    is_video_note: false,
                    created_at_ms: chrono::Utc::now().timestamp_millis(),
                },
                sender_id,
                Some(chat_id),
            )
            .expect("save media");

        let empty_router = ProviderRouter::new();
        empty_router.set_allow_local_fallback(false);

        // Case A: client already supplied VoiceItem.transcript
        let pretranscribed = MessageContent::Voice(VoiceItem {
            file_id: file_id.clone(),
            duration_seconds: 3,
            waveform: vec![4, 12],
            mime_type: "audio/wav".to_string(),
            size_bytes: wav_bytes.len() as u64,
            transcript: Some("桌面端已经识别出语音内容".to_string()),
        });
        let prep_a = prepare_server_bot_turn_media(
            &state,
            chat_id,
            sender_id,
            Some(MsgId(55)),
            Some(&pretranscribed),
            &bot_ws,
            &empty_router,
            &empty_router,
            "[Voice message]",
        )
        .await;
        assert_eq!(
            prep_a.transcript.as_deref(),
            Some("桌面端已经识别出语音内容")
        );
        assert!(prep_a.effective_prompt.contains("桌面端已经识别出语音内容"));
        assert!(prep_a.has_staged_files);

        // Case B: no client transcript and no server STT configured -> still stages file & guides `speech_to_text`
        let raw_voice = MessageContent::Voice(VoiceItem {
            file_id,
            duration_seconds: 3,
            waveform: vec![4, 12],
            mime_type: "audio/wav".to_string(),
            size_bytes: wav_bytes.len() as u64,
            transcript: None,
        });
        let prep_b = prepare_server_bot_turn_media(
            &state,
            chat_id,
            sender_id,
            Some(MsgId(56)),
            Some(&raw_voice),
            &bot_ws,
            &empty_router,
            &empty_router,
            "[Voice message]",
        )
        .await;
        assert!(prep_b.has_voice_or_audio);
        assert!(prep_b.has_staged_files);
        assert!(
            prep_b.effective_prompt.contains("speech_to_text")
                && prep_b
                    .effective_prompt
                    .contains("attachments/chat_9102/msg_56/voice.wav"),
            "when STT is unconfigured, prompt must still stage audio and instruct speech_to_text: {}",
            prep_b.effective_prompt
        );
    }
}

