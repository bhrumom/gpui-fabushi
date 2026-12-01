//! `com.atproto.label.*` labels, self-labels, definitions, and 2-item DRISL-CBOR `subscribeLabels` framing.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cbor::{AtBytes, decode_drisl_stream_item, from_drisl_value, to_drisl_cbor_serde};
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::label::{LABEL_VERSION_V1, MAX_LABEL_VAL_LEN, SignedLabel, UnsignedLabel};
use crate::lexicon::Validate;
use crate::lexicon::com_atproto::sync::{
    FIREHOSE_OP_ERROR, FIREHOSE_OP_MESSAGE, MAX_FIREHOSE_FRAME_BYTES, SubscribeReposErrorFrame,
    SubscribeReposFrameHeader,
};
use crate::richtext::validate_text_limits;
use crate::syntax::{Datetime, Did, Language};

/// Canonical ATProto global known label values (explicitly including 2026 `"bot"`).
pub const KNOWN_GLOBAL_LABELS: &[&str] = &[
    "!hide",
    "!warn",
    "!no-unauthenticated",
    "!takedown",
    "!suspend",
    "porn",
    "sexual",
    "nudity",
    "graphic-media",
    "bot",
];

/// Maximum number of self-labels permitted in a single `SelfLabels` attachment (`10`).
pub const MAX_SELF_LABELS: usize = 10;

/// Typed representation of `com.atproto.label.defs#labelValue` (known global labels + custom).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LabelValue {
    Hide,
    Warn,
    NoUnauthenticated,
    Takedown,
    Suspend,
    Porn,
    Sexual,
    Nudity,
    GraphicMedia,
    /// Official 2026 ATProto global label for automated / AI bot accounts.
    Bot,
    Custom(String),
}

impl LabelValue {
    /// Returns the exact wire string value.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Hide => "!hide",
            Self::Warn => "!warn",
            Self::NoUnauthenticated => "!no-unauthenticated",
            Self::Takedown => "!takedown",
            Self::Suspend => "!suspend",
            Self::Porn => "porn",
            Self::Sexual => "sexual",
            Self::Nudity => "nudity",
            Self::GraphicMedia => "graphic-media",
            Self::Bot => "bot",
            Self::Custom(s) => s.as_str(),
        }
    }

    /// Parses a label string into a known global `LabelValue` variant or `Custom`.
    pub fn from_val(s: &str) -> Self {
        match s {
            "!hide" => Self::Hide,
            "!warn" => Self::Warn,
            "!no-unauthenticated" => Self::NoUnauthenticated,
            "!takedown" => Self::Takedown,
            "!suspend" => Self::Suspend,
            "porn" => Self::Porn,
            "sexual" => Self::Sexual,
            "nudity" => Self::Nudity,
            "graphic-media" => Self::GraphicMedia,
            "bot" => Self::Bot,
            other => Self::Custom(other.to_owned()),
        }
    }

    /// Returns `true` if this value is in [`KNOWN_GLOBAL_LABELS`].
    pub fn is_known_global(&self) -> bool {
        KNOWN_GLOBAL_LABELS.contains(&self.as_str())
    }
}

impl fmt::Display for LabelValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for LabelValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LabelValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_val(&s))
    }
}

/// Wire schema for `com.atproto.label.defs#label` (interoperable with [`SignedLabel`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Label {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ver: Option<u64>,
    pub src: Did,
    pub uri: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    pub val: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neg: Option<bool>,
    pub cts: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<AtBytes>,
}

impl Label {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.label.defs#label";
        if let Some(ver) = self.ver
            && ver != LABEL_VERSION_V1
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("unsupported label version {ver}"),
            ));
        }
        if self.uri.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "uri must not be empty"));
        }
        if self.val.is_empty() || self.val.len() > MAX_LABEL_VAL_LEN {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "val length {} must be in 1..={MAX_LABEL_VAL_LEN}",
                    self.val.len()
                ),
            ));
        }
        Ok(())
    }

    /// Converts this wire label into an [`UnsignedLabel`] ready for signing or verification.
    pub fn to_unsigned(&self) -> Result<UnsignedLabel> {
        self.validate()?;
        Ok(UnsignedLabel {
            ver: self.ver.unwrap_or(LABEL_VERSION_V1),
            src: self.src.clone(),
            uri: self.uri.clone(),
            cid: self.cid,
            val: self.val.clone(),
            neg: self.neg.unwrap_or(false),
            cts: self.cts.clone(),
            exp: self.exp.clone(),
        })
    }
}

impl Validate for Label {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

impl From<SignedLabel> for Label {
    fn from(signed: SignedLabel) -> Self {
        Self {
            ver: Some(signed.label.ver),
            src: signed.label.src,
            uri: signed.label.uri,
            cid: signed.label.cid,
            val: signed.label.val,
            neg: if signed.label.neg { Some(true) } else { None },
            cts: signed.label.cts,
            exp: signed.label.exp,
            sig: Some(AtBytes(signed.sig)),
        }
    }
}

impl From<&SignedLabel> for Label {
    fn from(signed: &SignedLabel) -> Self {
        Self::from(signed.clone())
    }
}

impl TryFrom<Label> for SignedLabel {
    type Error = AtprotoError;

    fn try_from(label: Label) -> Result<Self> {
        let unsigned = label.to_unsigned()?;
        let Some(sig) = label.sig else {
            return Err(AtprotoError::Label(
                "cannot convert unsigned Label to SignedLabel: missing sig".to_owned(),
            ));
        };
        if sig.0.len() != 64 {
            return Err(AtprotoError::Label(format!(
                "signed label 'sig' must be 64 bytes, got {}",
                sig.0.len()
            )));
        }
        Ok(SignedLabel {
            label: unsigned,
            sig: sig.0,
        })
    }
}

/// Single self-applied label value (`com.atproto.label.defs#selfLabel`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfLabel {
    pub val: String,
}

impl SelfLabel {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.label.defs#selfLabel";
        if self.val.is_empty() || self.val.len() > MAX_LABEL_VAL_LEN {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "self-label val length {} must be in 1..={MAX_LABEL_VAL_LEN}",
                    self.val.len()
                ),
            ));
        }
        Ok(())
    }
}

impl Validate for SelfLabel {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Self-applied labels attached directly to a record (`com.atproto.label.defs#selfLabels`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfLabels {
    pub values: Vec<SelfLabel>,
}

impl SelfLabels {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.label.defs#selfLabels";
        if self.values.len() > MAX_SELF_LABELS {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "selfLabels count {} exceeds max {MAX_SELF_LABELS}",
                    self.values.len()
                ),
            ));
        }
        for label in &self.values {
            label.validate()?;
        }
        Ok(())
    }
}

impl Validate for SelfLabels {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Union wrapper used on records carrying `$type: "com.atproto.label.defs#selfLabels"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum RecordLabels {
    #[serde(rename = "com.atproto.label.defs#selfLabels")]
    SelfLabels(SelfLabels),
}

impl RecordLabels {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::SelfLabels(labels) => labels.validate(),
        }
    }
}

impl Validate for RecordLabels {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Localized strings for a custom label definition (`com.atproto.label.defs#labelValueDefinitionStrings`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelValueDefinitionStrings {
    pub lang: Language,
    pub name: String,
    pub description: String,
}

impl LabelValueDefinitionStrings {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.label.defs#labelValueDefinitionStrings";
        if self.name.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "name must not be empty"));
        }
        validate_text_limits(&self.name, 640, 64)
            .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("name: {e}")))?;
        if self.description.is_empty() {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "description must not be empty",
            ));
        }
        validate_text_limits(&self.description, 100_000, 10_000)
            .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("description: {e}")))
    }
}

impl Validate for LabelValueDefinitionStrings {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Custom labeler policy definition (`com.atproto.label.defs#labelValueDefinition`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelValueDefinition {
    pub identifier: String,
    /// `"inform"`, `"alert"`, or `"none"`.
    pub severity: String,
    /// `"content"`, `"media"`, or `"none"`.
    pub blurs: String,
    /// Optional default setting: `"ignore"`, `"warn"`, or `"hide"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_setting: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adult_only: Option<bool>,
    pub locales: Vec<LabelValueDefinitionStrings>,
}

impl LabelValueDefinition {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.label.defs#labelValueDefinition";
        if self.identifier.is_empty()
            || self.identifier.len() > 100
            || !self
                .identifier
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "identifier must be 1..=100 lowercase ASCII letters or hyphens",
            ));
        }
        if !matches!(self.severity.as_str(), "inform" | "alert" | "none") {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("invalid severity '{}'", self.severity),
            ));
        }
        if !matches!(self.blurs.as_str(), "content" | "media" | "none") {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("invalid blurs '{}'", self.blurs),
            ));
        }
        if let Some(setting) = &self.default_setting
            && !matches!(setting.as_str(), "ignore" | "warn" | "hide")
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("invalid defaultSetting '{setting}'"),
            ));
        }
        for locale in &self.locales {
            locale.validate()?;
        }
        Ok(())
    }
}

impl Validate for LabelValueDefinition {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `com.atproto.label.queryLabels`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryLabelsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub labels: Vec<Label>,
}

/// `#labels` batch payload for `com.atproto.label.subscribeLabels`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelsEvent {
    pub seq: i64,
    pub labels: Vec<Label>,
}

/// `#info` informational message for `com.atproto.label.subscribeLabels`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelInfoEvent {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Typed `com.atproto.label.subscribeLabels` event message (`op == 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubscribeLabelsMessage {
    Labels(LabelsEvent),
    Info(LabelInfoEvent),
}

impl SubscribeLabelsMessage {
    /// Returns the wire frame header discriminator string `t`.
    pub fn frame_type(&self) -> &'static str {
        match self {
            Self::Labels(_) => "#labels",
            Self::Info(_) => "#info",
        }
    }
}

/// Decoded binary `com.atproto.label.subscribeLabels` WebSocket frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubscribeLabelsFrame {
    Message(SubscribeLabelsMessage),
    Error(SubscribeReposErrorFrame),
}

/// Encodes a [`SubscribeLabelsMessage`] as an exact 2-item concatenated DRISL-CBOR wire frame.
pub fn encode_labels_frame(msg: &SubscribeLabelsMessage) -> Result<Vec<u8>> {
    let header = SubscribeReposFrameHeader {
        op: FIREHOSE_OP_MESSAGE,
        t: Some(msg.frame_type().to_owned()),
    };
    let mut out = to_drisl_cbor_serde(&header)?;
    let body = match msg {
        SubscribeLabelsMessage::Labels(evt) => {
            for label in &evt.labels {
                label.validate()?;
            }
            to_drisl_cbor_serde(evt)?
        }
        SubscribeLabelsMessage::Info(evt) => to_drisl_cbor_serde(evt)?,
    };
    out.extend_from_slice(&body);
    if out.len() > MAX_FIREHOSE_FRAME_BYTES {
        return Err(AtprotoError::Firehose(format!(
            "encoded subscribeLabels frame {} bytes exceeds max {MAX_FIREHOSE_FRAME_BYTES}",
            out.len()
        )));
    }
    Ok(out)
}

/// Encodes an error frame (`op: -1`) for `com.atproto.label.subscribeLabels`.
pub fn encode_labels_error(err: &SubscribeReposErrorFrame) -> Result<Vec<u8>> {
    let header = SubscribeReposFrameHeader {
        op: FIREHOSE_OP_ERROR,
        t: None,
    };
    let mut out = to_drisl_cbor_serde(&header)?;
    let body = to_drisl_cbor_serde(err)?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Strictly decodes a 2-item concatenated DRISL-CBOR `subscribeLabels` binary wire frame.
pub fn decode_labels_frame(bytes: &[u8]) -> Result<SubscribeLabelsFrame> {
    if bytes.is_empty() {
        return Err(AtprotoError::Firehose("empty subscribeLabels frame".to_owned()));
    }
    if bytes.len() > MAX_FIREHOSE_FRAME_BYTES {
        return Err(AtprotoError::Firehose(format!(
            "subscribeLabels frame {} bytes exceeds max {MAX_FIREHOSE_FRAME_BYTES}",
            bytes.len()
        )));
    }
    let (header_val, after_header) = decode_drisl_stream_item(bytes)?;
    if after_header.is_empty() {
        return Err(AtprotoError::Firehose(
            "subscribeLabels frame must contain exactly 2 DRISL-CBOR items, found 1".to_owned(),
        ));
    }
    let (payload_val, trailing) = decode_drisl_stream_item(after_header)?;
    if !trailing.is_empty() {
        return Err(AtprotoError::Firehose(format!(
            "subscribeLabels frame must contain exactly 2 DRISL-CBOR items, found {} trailing bytes",
            trailing.len()
        )));
    }

    let header: SubscribeReposFrameHeader = from_drisl_value(header_val)?;
    match header.op {
        FIREHOSE_OP_MESSAGE => {
            let tag = header.t.as_deref().ok_or_else(|| {
                AtprotoError::Firehose(
                    "subscribeLabels message header (op=1) missing 't' field".to_owned(),
                )
            })?;
            let msg = match tag {
                "#labels" => {
                    let evt: LabelsEvent = from_drisl_value(payload_val)?;
                    for label in &evt.labels {
                        label.validate()?;
                    }
                    SubscribeLabelsMessage::Labels(evt)
                }
                "#info" => SubscribeLabelsMessage::Info(from_drisl_value(payload_val)?),
                other => {
                    return Err(AtprotoError::Firehose(format!(
                        "unknown subscribeLabels frame type '{other}'"
                    )));
                }
            };
            Ok(SubscribeLabelsFrame::Message(msg))
        }
        FIREHOSE_OP_ERROR => {
            if header.t.is_some() {
                return Err(AtprotoError::Firehose(
                    "subscribeLabels error header (op=-1) must not include 't'".to_owned(),
                ));
            }
            let err: SubscribeReposErrorFrame = from_drisl_value(payload_val)?;
            Ok(SubscribeLabelsFrame::Error(err))
        }
        other => Err(AtprotoError::Firehose(format!(
            "unsupported subscribeLabels frame op {other} (expected 1 or -1)"
        ))),
    }
}
