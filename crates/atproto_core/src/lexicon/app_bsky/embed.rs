//! `app.bsky.embed.*` — all 6 record embed types and all hydrated embed view types.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::actor::ProfileViewBasic;
use crate::lexicon::app_bsky::feed::{BlockedAuthor, GeneratorView};
use crate::lexicon::app_bsky::graph::{ListView, StarterPackViewBasic};
use crate::lexicon::app_bsky::labeler::LabelerView;
use crate::lexicon::com_atproto::label::Label;
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::{Validate, validate_blob, validate_opt_text, validate_uri_str};
use crate::repo::BlobRef;
use crate::richtext::validate_text_limits;
use crate::syntax::{AtUri, Datetime, Language};

/// Maximum image blob size in `images` and `gallery` embeds (`2,000,000` bytes).
pub const MAX_EMBED_IMAGE_BYTES: u64 = 2_000_000;

/// Maximum external link thumbnail blob size (`1,000,000` bytes).
pub const MAX_EMBED_THUMB_BYTES: u64 = 1_000_000;

/// Maximum video blob size (`300,000,000` bytes).
pub const MAX_EMBED_VIDEO_BYTES: u64 = 300_000_000;

/// Maximum VTT caption file size (`20,000` bytes).
pub const MAX_VIDEO_CAPTION_BYTES: u64 = 20_000;

/// Pixel aspect ratio hint (`app.bsky.embed.defs#aspectRatio`, width & height >= 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AspectRatio {
    pub width: u32,
    pub height: u32,
}

impl AspectRatio {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.defs#aspectRatio";
        if self.width == 0 || self.height == 0 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "aspectRatio width and height must both be >= 1",
            ));
        }
        Ok(())
    }
}

impl Validate for AspectRatio {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Single image entry inside `app.bsky.embed.images` or `app.bsky.embed.gallery`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedImage {
    pub image: BlobRef,
    pub alt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatio>,
}

impl EmbedImage {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.images#image";
        validate_blob(SCHEMA, "image", &self.image, MAX_EMBED_IMAGE_BYTES, &["image/*"])?;
        validate_text_limits(&self.alt, 20_000, 2_000)
            .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("alt: {e}")))?;
        if let Some(ar) = &self.aspect_ratio {
            ar.validate()?;
        }
        Ok(())
    }
}

impl Validate for EmbedImage {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// 1..=4 image set embed (`app.bsky.embed.images`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedImages {
    pub images: Vec<EmbedImage>,
}

impl EmbedImages {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.images";
        if self.images.is_empty() || self.images.len() > 4 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("images count {} must be in 1..=4", self.images.len()),
            ));
        }
        for img in &self.images {
            img.validate()?;
        }
        Ok(())
    }
}

impl Validate for EmbedImages {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// External link metadata (`app.bsky.embed.external#external`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalObject {
    pub uri: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<BlobRef>,
}

impl ExternalObject {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.external#external";
        validate_uri_str(SCHEMA, "uri", &self.uri, 2_048)?;
        if let Some(thumb) = &self.thumb {
            validate_blob(SCHEMA, "thumb", thumb, MAX_EMBED_THUMB_BYTES, &["image/*"])?;
        }
        Ok(())
    }
}

impl Validate for ExternalObject {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// External website link card embed (`app.bsky.embed.external`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedExternal {
    pub external: ExternalObject,
}

impl EmbedExternal {
    pub fn validate(&self) -> Result<()> {
        self.external.validate()
    }
}

impl Validate for EmbedExternal {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Quoted ATProto record embed (`app.bsky.embed.record`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedRecord {
    pub record: StrongRef,
}

/// WebVTT caption attachment for `app.bsky.embed.video#caption`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoCaption {
    pub lang: Language,
    pub file: BlobRef,
}

impl VideoCaption {
    pub fn validate(&self) -> Result<()> {
        validate_blob(
            "app.bsky.embed.video#caption",
            "file",
            &self.file,
            MAX_VIDEO_CAPTION_BYTES,
            &["text/vtt"],
        )
    }
}

impl Validate for VideoCaption {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// MP4 video embed (`app.bsky.embed.video`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedVideo {
    pub video: BlobRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<Vec<VideoCaption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
}

impl EmbedVideo {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.video";
        validate_blob(SCHEMA, "video", &self.video, MAX_EMBED_VIDEO_BYTES, &["video/mp4"])?;
        if let Some(captions) = &self.captions {
            if captions.len() > 20 {
                return Err(AtprotoError::lexicon(
                    SCHEMA,
                    format!("captions count {} exceeds max 20", captions.len()),
                ));
            }
            for cap in captions {
                cap.validate()?;
            }
        }
        validate_opt_text(SCHEMA, "alt", self.alt.as_deref(), 10_000, 1_000)?;
        if let Some(ar) = &self.aspect_ratio {
            ar.validate()?;
        }
        if let Some(pres) = &self.presentation
            && !matches!(pres.as_str(), "default" | "gif")
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("invalid video presentation '{pres}' (expected 'default' or 'gif')"),
            ));
        }
        Ok(())
    }
}

impl Validate for EmbedVideo {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Extended 1..=20 image gallery embed (`app.bsky.embed.gallery`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedGallery {
    pub images: Vec<EmbedImage>,
}

impl EmbedGallery {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.embed.gallery";
        if self.images.is_empty() || self.images.len() > 20 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("gallery images count {} must be in 1..=20", self.images.len()),
            ));
        }
        for img in &self.images {
            img.validate()?;
        }
        Ok(())
    }
}

impl Validate for EmbedGallery {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Media union nested inside `app.bsky.embed.recordWithMedia`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum EmbedMedia {
    #[serde(rename = "app.bsky.embed.images")]
    Images(EmbedImages),
    #[serde(rename = "app.bsky.embed.video")]
    Video(EmbedVideo),
    #[serde(rename = "app.bsky.embed.external")]
    External(EmbedExternal),
    #[serde(rename = "app.bsky.embed.gallery")]
    Gallery(EmbedGallery),
}

impl EmbedMedia {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Images(v) => v.validate(),
            Self::Video(v) => v.validate(),
            Self::External(v) => v.validate(),
            Self::Gallery(v) => v.validate(),
        }
    }
}

impl Validate for EmbedMedia {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Combined quote record + media embed (`app.bsky.embed.recordWithMedia`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedRecordWithMedia {
    pub record: EmbedRecord,
    pub media: EmbedMedia,
}

impl EmbedRecordWithMedia {
    pub fn validate(&self) -> Result<()> {
        self.media.validate()
    }
}

impl Validate for EmbedRecordWithMedia {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Top-level record embed union covering all 6 canonical `app.bsky.embed.*` record types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum RecordEmbed {
    #[serde(rename = "app.bsky.embed.images")]
    Images(EmbedImages),
    #[serde(rename = "app.bsky.embed.external")]
    External(EmbedExternal),
    #[serde(rename = "app.bsky.embed.record")]
    Record(EmbedRecord),
    #[serde(rename = "app.bsky.embed.recordWithMedia")]
    RecordWithMedia(EmbedRecordWithMedia),
    #[serde(rename = "app.bsky.embed.video")]
    Video(EmbedVideo),
    #[serde(rename = "app.bsky.embed.gallery")]
    Gallery(EmbedGallery),
}

impl RecordEmbed {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Images(v) => v.validate(),
            Self::External(v) => v.validate(),
            Self::Record(_) => Ok(()),
            Self::RecordWithMedia(v) => v.validate(),
            Self::Video(v) => v.validate(),
            Self::Gallery(v) => v.validate(),
        }
    }
}

impl Validate for RecordEmbed {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Hydrated image view (`app.bsky.embed.images#viewImage`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedImageView {
    pub thumb: String,
    pub fullsize: String,
    pub alt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatio>,
}

/// Hydrated images embed view (`app.bsky.embed.images#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedImagesView {
    pub images: Vec<EmbedImageView>,
}

/// Hydrated gallery embed view (`app.bsky.embed.gallery#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedGalleryView {
    pub images: Vec<EmbedImageView>,
}

/// Hydrated external link view object (`app.bsky.embed.external#viewExternal`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedExternalViewObject {
    pub uri: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

/// Hydrated external link embed view (`app.bsky.embed.external#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedExternalView {
    pub external: EmbedExternalViewObject,
}

/// Hydrated video embed view (`app.bsky.embed.video#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedVideoView {
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub playlist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
}

/// Hydrated quoted post record (`app.bsky.embed.record#viewRecord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewRecord {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub author: ProfileViewBasic,
    pub value: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repost_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeds: Option<Vec<EmbedView>>,
    pub indexed_at: Datetime,
}

/// Tombstone for deleted/missing quoted record (`app.bsky.embed.record#viewNotFound`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewNotFound {
    pub uri: AtUri,
    pub not_found: bool,
}

/// Tombstone for blocked quoted record (`app.bsky.embed.record#viewBlocked`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewBlocked {
    pub uri: AtUri,
    pub blocked: bool,
    pub author: BlockedAuthor,
}

/// Tombstone for postgate-detached quoted record (`app.bsky.embed.record#viewDetached`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewDetached {
    pub uri: AtUri,
    pub detached: bool,
}

/// Union inside `app.bsky.embed.record#view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum EmbedRecordViewUnion {
    #[serde(rename = "app.bsky.embed.record#viewRecord")]
    ViewRecord(Box<ViewRecord>),
    #[serde(rename = "app.bsky.embed.record#viewNotFound")]
    ViewNotFound(ViewNotFound),
    #[serde(rename = "app.bsky.embed.record#viewBlocked")]
    ViewBlocked(ViewBlocked),
    #[serde(rename = "app.bsky.embed.record#viewDetached")]
    ViewDetached(ViewDetached),
    #[serde(rename = "app.bsky.feed.defs#generatorView")]
    GeneratorView(Box<GeneratorView>),
    #[serde(rename = "app.bsky.graph.defs#listView")]
    ListView(Box<ListView>),
    #[serde(rename = "app.bsky.labeler.defs#labelerView")]
    LabelerView(Box<LabelerView>),
    #[serde(rename = "app.bsky.graph.defs#starterPackViewBasic")]
    StarterPackViewBasic(Box<StarterPackViewBasic>),
}

/// Hydrated record embed view (`app.bsky.embed.record#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedRecordView {
    pub record: EmbedRecordViewUnion,
}

/// Hydrated media view nested inside `app.bsky.embed.recordWithMedia#view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum EmbedMediaView {
    #[serde(rename = "app.bsky.embed.images#view")]
    Images(EmbedImagesView),
    #[serde(rename = "app.bsky.embed.video#view")]
    Video(EmbedVideoView),
    #[serde(rename = "app.bsky.embed.external#view")]
    External(EmbedExternalView),
    #[serde(rename = "app.bsky.embed.gallery#view")]
    Gallery(EmbedGalleryView),
}

/// Hydrated recordWithMedia embed view (`app.bsky.embed.recordWithMedia#view`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedRecordWithMediaView {
    pub record: EmbedRecordView,
    pub media: Box<EmbedMediaView>,
}

/// Top-level hydrated embed view union on `PostView` and `ViewRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum EmbedView {
    #[serde(rename = "app.bsky.embed.images#view")]
    Images(EmbedImagesView),
    #[serde(rename = "app.bsky.embed.external#view")]
    External(EmbedExternalView),
    #[serde(rename = "app.bsky.embed.record#view")]
    Record(EmbedRecordView),
    #[serde(rename = "app.bsky.embed.recordWithMedia#view")]
    RecordWithMedia(EmbedRecordWithMediaView),
    #[serde(rename = "app.bsky.embed.video#view")]
    Video(EmbedVideoView),
    #[serde(rename = "app.bsky.embed.gallery#view")]
    Gallery(EmbedGalleryView),
}
