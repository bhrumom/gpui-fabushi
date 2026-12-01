//! `app.bsky.draft.*` private composer draft schemas.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::lexicon::app_bsky::feed::{PostgateEmbeddingRule, ThreadgateAllowRule};
use crate::lexicon::com_atproto::label::RecordLabels;
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::richtext::validate_post_text;
use crate::syntax::{Datetime, Language};

/// Local media attachment path reference (`app.bsky.draft.defs#draftEmbedLocalRef`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedLocalRef {
    pub path: String,
}

/// Caption attachment for a draft video (`app.bsky.draft.defs#draftEmbedCaption`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedCaption {
    pub lang: Language,
    pub content: String,
}

/// Draft image attachment (`app.bsky.draft.defs#draftEmbedImage`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedImage {
    pub local_ref: DraftEmbedLocalRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

/// Draft video attachment (`app.bsky.draft.defs#draftEmbedVideo`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedVideo {
    pub local_ref: DraftEmbedLocalRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<Vec<DraftEmbedCaption>>,
}

/// Draft external link card attachment (`app.bsky.draft.defs#draftEmbedExternal`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedExternal {
    pub uri: String,
}

/// Draft quote record attachment (`app.bsky.draft.defs#draftEmbedRecord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftEmbedRecord {
    pub record: StrongRef,
}

/// Single post within a multi-post draft thread (`app.bsky.draft.defs#draftPost`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftPost {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_images: Option<Vec<DraftEmbedImage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_videos: Option<Vec<DraftEmbedVideo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_externals: Option<Vec<DraftEmbedExternal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_records: Option<Vec<DraftEmbedRecord>>,
}

impl DraftPost {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.draft.defs#draftPost";
        validate_post_text(&self.text)
            .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("text: {e}")))?;
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        if let Some(imgs) = &self.embed_images
            && imgs.len() > 4
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("draft embedImages count {} exceeds max 4", imgs.len()),
            ));
        }
        Ok(())
    }
}

impl Validate for DraftPost {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Multi-post composer draft (`app.bsky.draft.defs#draft`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub posts: Vec<DraftPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub langs: Option<Vec<Language>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgate_embedding_rules: Option<Vec<PostgateEmbeddingRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threadgate_allow: Option<Vec<ThreadgateAllowRule>>,
}

impl Draft {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.draft.defs#draft";
        if self.posts.is_empty() {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "draft posts array must contain at least one post",
            ));
        }
        for post in &self.posts {
            post.validate()?;
        }
        if let Some(langs) = &self.langs
            && langs.len() > 3
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("draft langs count {} exceeds max 3", langs.len()),
            ));
        }
        Ok(())
    }
}

impl Validate for Draft {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Stored draft view (`app.bsky.draft.defs#draftView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftView {
    pub id: String,
    pub draft: Draft,
    pub created_at: Datetime,
    pub updated_at: Datetime,
}

/// Output of `app.bsky.draft.getDrafts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetDraftsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub drafts: Vec<DraftView>,
}
