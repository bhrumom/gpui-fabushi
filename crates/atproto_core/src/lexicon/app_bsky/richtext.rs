//! `app.bsky.richtext.facet` schema types (`Facet`, `ByteSlice`, `FacetFeature`).

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::{Validate, validate_uri_str};
use crate::richtext::{TAG_MAX_BYTES, TAG_MAX_GRAPHEMES, validate_text_limits};
use crate::syntax::Did;

/// UTF-8 byte range `[byte_start, byte_end)` indexing into a post or bio string.
///
/// Indices are strictly zero-based UTF-8 byte offsets (inclusive start, exclusive end),
/// NEVER UTF-16 code units or Unicode scalar indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteSlice {
    pub byte_start: usize,
    pub byte_end: usize,
}

impl ByteSlice {
    /// Creates a new `ByteSlice`.
    pub const fn new(byte_start: usize, byte_end: usize) -> Self {
        Self {
            byte_start,
            byte_end,
        }
    }
}

/// Feature annotation attached to a rich-text [`Facet`] (`app.bsky.richtext.facet#*`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum FacetFeature {
    /// Mention of another ATProto account by DID (`app.bsky.richtext.facet#mention`).
    #[serde(rename = "app.bsky.richtext.facet#mention")]
    Mention { did: Did },
    /// Hyperlink target URI (`app.bsky.richtext.facet#link`).
    #[serde(rename = "app.bsky.richtext.facet#link")]
    Link { uri: String },
    /// Hashtag value WITHOUT the leading `#` (`app.bsky.richtext.facet#tag`).
    #[serde(rename = "app.bsky.richtext.facet#tag")]
    Tag { tag: String },
}

impl FacetFeature {
    /// Validates Lexicon constraints on this facet feature.
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.richtext.facet";
        match self {
            Self::Mention { did } => {
                Did::parse(did.as_str())?;
                Ok(())
            }
            Self::Link { uri } => validate_uri_str(SCHEMA, "link.uri", uri, 2048),
            Self::Tag { tag } => {
                if tag.is_empty() {
                    return Err(AtprotoError::lexicon(SCHEMA, "tag must not be empty"));
                }
                if tag.starts_with('#') || tag.starts_with('＃') {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        "tag feature value must not include leading '#'",
                    ));
                }
                if tag.chars().any(char::is_whitespace) {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        "tag must not contain whitespace",
                    ));
                }
                validate_text_limits(tag, TAG_MAX_BYTES, TAG_MAX_GRAPHEMES)
                    .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("tag: {e}")))
            }
        }
    }
}

impl Validate for FacetFeature {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Annotation of a UTF-8 sub-string within rich text (`app.bsky.richtext.facet`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Facet {
    pub index: ByteSlice,
    pub features: Vec<FacetFeature>,
}

impl Facet {
    /// Validates facet structure independently of host text length.
    ///
    /// Use [`crate::richtext::validate_facets`] to also enforce UTF-8 char boundaries
    /// and bounds against the host text string.
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.richtext.facet";
        if self.index.byte_start >= self.index.byte_end {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "byteStart ({}) must be strictly less than byteEnd ({})",
                    self.index.byte_start, self.index.byte_end
                ),
            ));
        }
        if self.features.is_empty() {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "facet features array must not be empty",
            ));
        }
        for feature in &self.features {
            feature.validate()?;
        }
        Ok(())
    }
}

impl Validate for Facet {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}
