use crate::cards::{InvoiceCard, PollCard, TodoCard};
use crate::e2ee::EncryptedEnvelope;
use serde::{Deserialize, Serialize};

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_voice_mime() -> String {
    "audio/ogg".to_string()
}

fn default_animation_mime() -> String {
    "video/mp4".to_string()
}

fn default_octet_stream_mime() -> String {
    "application/octet-stream".to_string()
}

fn default_video_note_diameter() -> u32 {
    240
}

fn default_live_period_seconds() -> u32 {
    900
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum MessageEntityType {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Spoiler,
    Code,
    Pre {
        language: Option<String>,
    },
    Url,
    TextUrl {
        url: String,
    },
    Mention,
    Hashtag,
    BotCommand,
    CustomEmoji {
        document_id: u64,
    },
    Blockquote {
        #[serde(default)]
        collapsed: bool,
    },
    MentionName {
        user_id: i64,
    },
    Email,
    Phone,
    Cashtag,
    BankCard,
    FormattedDate {
        timestamp: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    DiffInsert,
    DiffDelete,
    DiffReplace,
}

pub type MessageEntityKind = MessageEntityType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityValidationError {
    NegativeOffset(i64),
    NonPositiveLength(i64),
    ZeroLength,
    OffsetOverflow {
        offset: u32,
        length: u32,
    },
    OutOfBounds {
        offset: u32,
        length: u32,
        utf16_len: usize,
    },
    SurrogateBoundarySplit {
        index: usize,
    },
}

impl std::fmt::Display for EntityValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NegativeOffset(o) => write!(f, "entity offset cannot be negative: {o}"),
            Self::NonPositiveLength(l) => write!(f, "entity length must be positive: {l}"),
            Self::ZeroLength => write!(f, "entity length must be > 0"),
            Self::OffsetOverflow { offset, length } => {
                write!(f, "entity range overflow: offset={offset}, length={length}")
            }
            Self::OutOfBounds {
                offset,
                length,
                utf16_len,
            } => write!(
                f,
                "entity range [{offset}..+{length}] exceeds text UTF-16 length {utf16_len}"
            ),
            Self::SurrogateBoundarySplit { index } => {
                write!(
                    f,
                    "entity boundary splits UTF-16 surrogate pair at index {index}"
                )
            }
        }
    }
}

impl std::error::Error for EntityValidationError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageEntity {
    /// Offset in UTF-16 code units from the start of the message text.
    pub offset: u32,
    /// Length of the entity in UTF-16 code units.
    pub length: u32,
    pub entity_type: MessageEntityType,
}

impl MessageEntity {
    pub fn new(offset: u32, length: u32, entity_type: MessageEntityType) -> Self {
        Self {
            offset,
            length,
            entity_type,
        }
    }

    /// Extracts the UTF-16 code units corresponding to this entity from a UTF-16 slice.
    pub fn extract_utf16<'a>(&self, utf16_units: &'a [u16]) -> Option<&'a [u16]> {
        let end_u32 = self.offset.checked_add(self.length)?;
        let start = usize::try_from(self.offset).ok()?;
        let end = usize::try_from(end_u32).ok()?;
        if end <= utf16_units.len() {
            Some(&utf16_units[start..end])
        } else {
            None
        }
    }

    /// Extracts the text covered by this entity from a string slice, respecting UTF-16 code-unit boundaries.
    pub fn extract_text(&self, text: &str) -> Option<String> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let slice = self.extract_utf16(&utf16)?;
        String::from_utf16(slice).ok()
    }

    /// Creates an entity from a substring of a text, computing UTF-16 code units offsets.
    /// Handles both direct memory subslices and string pattern matches.
    pub fn from_str_subslice(
        full_text: &str,
        subslice: &str,
        entity_type: MessageEntityType,
    ) -> Option<Self> {
        let full_ptr = full_text.as_ptr() as usize;
        let sub_ptr = subslice.as_ptr() as usize;
        let byte_offset =
            if sub_ptr >= full_ptr && sub_ptr + subslice.len() <= full_ptr + full_text.len() {
                sub_ptr - full_ptr
            } else {
                full_text.find(subslice)?
            };
        let prefix = &full_text[..byte_offset];
        let offset = prefix.encode_utf16().count() as u32;
        let length = subslice.encode_utf16().count() as u32;
        Some(Self::new(offset, length, entity_type))
    }

    /// Validates this entity against pre-encoded UTF-16 code units, rejecting zero length,
    /// overflow, out-of-bounds spans, and splits across UTF-16 surrogate pairs.
    pub fn validate_utf16_units(&self, utf16_units: &[u16]) -> Result<(), EntityValidationError> {
        if self.length == 0 {
            return Err(EntityValidationError::ZeroLength);
        }
        let end_u32 =
            self.offset
                .checked_add(self.length)
                .ok_or(EntityValidationError::OffsetOverflow {
                    offset: self.offset,
                    length: self.length,
                })?;
        let start =
            usize::try_from(self.offset).map_err(|_| EntityValidationError::OffsetOverflow {
                offset: self.offset,
                length: self.length,
            })?;
        let end = usize::try_from(end_u32).map_err(|_| EntityValidationError::OffsetOverflow {
            offset: self.offset,
            length: self.length,
        })?;
        if end > utf16_units.len() {
            return Err(EntityValidationError::OutOfBounds {
                offset: self.offset,
                length: self.length,
                utf16_len: utf16_units.len(),
            });
        }
        let is_high = |u: u16| (0xD800..=0xDBFF).contains(&u);
        let is_low = |u: u16| (0xDC00..=0xDFFF).contains(&u);
        if is_low(utf16_units[start]) {
            return Err(EntityValidationError::SurrogateBoundarySplit { index: start });
        }
        if is_high(utf16_units[end - 1]) {
            return Err(EntityValidationError::SurrogateBoundarySplit { index: end });
        }
        if String::from_utf16(&utf16_units[start..end]).is_err() {
            return Err(EntityValidationError::SurrogateBoundarySplit { index: start });
        }
        Ok(())
    }

    /// Validates this entity's UTF-16 span against `text`.
    pub fn validate_utf16(&self, text: &str) -> Result<(), EntityValidationError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        self.validate_utf16_units(&units)
    }
}

/// Validates all entities against a single UTF-16 encoding of `text`.
pub fn validate_message_entities(
    text: &str,
    entities: &[MessageEntity],
) -> Result<(), EntityValidationError> {
    if entities.is_empty() {
        return Ok(());
    }
    let utf16_units: Vec<u16> = text.encode_utf16().collect();
    for entity in entities {
        entity.validate_utf16_units(&utf16_units)?;
    }
    Ok(())
}

/// Validates signed offset/length pairs (e.g., from external JSON/Bot API payloads)
/// against `text` in UTF-16 code units.
pub fn validate_signed_utf16_range(
    text: &str,
    offset: i64,
    length: i64,
) -> Result<(u32, u32), EntityValidationError> {
    if offset < 0 {
        return Err(EntityValidationError::NegativeOffset(offset));
    }
    if length <= 0 {
        return Err(EntityValidationError::NonPositiveLength(length));
    }
    let o = u32::try_from(offset).map_err(|_| EntityValidationError::OffsetOverflow {
        offset: u32::MAX,
        length: u32::try_from(length).unwrap_or(u32::MAX),
    })?;
    let l = u32::try_from(length).map_err(|_| EntityValidationError::OffsetOverflow {
        offset: o,
        length: u32::MAX,
    })?;
    MessageEntity::new(o, l, MessageEntityType::Bold).validate_utf16(text)?;
    Ok((o, l))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaThumbnail {
    pub file_id: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<MediaThumbnail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceItem {
    pub file_id: String,
    #[serde(default, alias = "duration")]
    pub duration_seconds: u32,
    #[serde(default)]
    pub waveform: Vec<u8>,
    #[serde(default = "default_voice_mime")]
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoNoteItem {
    pub file_id: String,
    #[serde(default, alias = "duration")]
    pub duration_seconds: u32,
    #[serde(default = "default_video_note_diameter", alias = "length")]
    pub diameter: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<MediaThumbnail>,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StickerItem {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_name: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_animated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<MediaThumbnail>,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnimationItem {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default = "default_animation_mime")]
    pub mime_type: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default, alias = "duration")]
    pub duration_seconds: u32,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<MediaThumbnail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactItem {
    pub phone_number: String,
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcard: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocationItem {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizontal_accuracy: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveLocationItem {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizontal_accuracy: Option<f64>,
    #[serde(default = "default_live_period_seconds", alias = "live_period")]
    pub live_period_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proximity_alert_radius: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VenueItem {
    pub latitude: f64,
    pub longitude: f64,
    pub title: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foursquare_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foursquare_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPageItem {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_instant_view: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_large_media: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_small_media: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiceItem {
    pub emoji: String,
    pub value: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallItem {
    pub call_id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discard_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceActionItem {
    pub action: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_user_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlWidgetItem {
    pub widget_id: String,
    pub bot_id: u64,
    pub title: String,
    pub widget_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum MessageContent {
    Text {
        text: String,
        #[serde(default)]
        entities: Vec<MessageEntity>,
    },
    Media(MediaItem),
    Voice(VoiceItem),
    VideoNote(VideoNoteItem),
    Todo(TodoCard),
    Poll(PollCard),
    Invoice(InvoiceCard),
    GenerativeCard(crate::cards::GenerativeCard),
    Photo {
        file_id: String,
        #[serde(default)]
        caption: Option<String>,
        #[serde(default)]
        width: u32,
        #[serde(default)]
        height: u32,
    },
    Video {
        file_id: String,
        #[serde(default, alias = "duration_seconds")]
        duration: u32,
        #[serde(default)]
        width: u32,
        #[serde(default)]
        height: u32,
        #[serde(default)]
        caption: Option<String>,
    },
    Audio {
        file_id: String,
        #[serde(default, alias = "duration_seconds")]
        duration: u32,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        performer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    Document {
        file_id: String,
        #[serde(default)]
        file_name: String,
        #[serde(default = "default_octet_stream_mime")]
        mime_type: String,
        #[serde(default)]
        size_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    Encrypted(EncryptedEnvelope),
    Sticker(StickerItem),
    Animation(AnimationItem),
    Contact(ContactItem),
    Location(LocationItem),
    LiveLocation(LiveLocationItem),
    Venue(VenueItem),
    WebPage(WebPageItem),
    Dice(DiceItem),
    Call(CallItem),
    ServiceAction(ServiceActionItem),
    HtmlWidget(HtmlWidgetItem),
}

impl MessageContent {
    pub fn plain_text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            entities: Vec::new(),
        }
    }

    pub fn text_with_entities(text: impl Into<String>, entities: Vec<MessageEntity>) -> Self {
        Self::Text {
            text: text.into(),
            entities,
        }
    }
}

#[cfg(test)]
mod caption_tests {
    use super::*;

    #[test]
    fn document_and_audio_caption_roundtrip_and_backward_compat() {
        let doc = MessageContent::Document {
            file_id: "fid_1".to_string(),
            file_name: "Ultra 0刀开通脚本.zip".to_string(),
            mime_type: "application/zip".to_string(),
            size_bytes: 230_400,
            caption: Some("测试这个脚本".to_string()),
        };
        let encoded = serde_json::to_value(&doc).expect("serialize doc");
        assert_eq!(encoded["data"]["caption"], "测试这个脚本");
        let decoded: MessageContent = serde_json::from_value(encoded).expect("deserialize doc");
        assert_eq!(decoded, doc);

        // Legacy payload without caption field deserializes cleanly as caption: None
        let legacy_doc: MessageContent = serde_json::from_value(serde_json::json!({
            "type": "Document",
            "data": {
                "file_id": "fid_old",
                "file_name": "old.pdf",
                "mime_type": "application/pdf",
                "size_bytes": 1024
            }
        }))
        .expect("deserialize legacy doc");
        match legacy_doc {
            MessageContent::Document { caption, .. } => assert_eq!(caption, None),
            other => panic!("expected Document, got {other:?}"),
        }

        let audio = MessageContent::Audio {
            file_id: "fid_aud_1".to_string(),
            duration: 18,
            title: Some("demo.mp3".to_string()),
            performer: None,
            caption: Some("帮我听一下这段音频".to_string()),
        };
        let enc_aud = serde_json::to_value(&audio).expect("serialize audio");
        assert_eq!(enc_aud["data"]["caption"], "帮我听一下这段音频");
        let dec_aud: MessageContent = serde_json::from_value(enc_aud).expect("deserialize audio");
        assert_eq!(dec_aud, audio);
    }
}

