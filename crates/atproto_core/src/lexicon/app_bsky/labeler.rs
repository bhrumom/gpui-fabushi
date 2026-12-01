//! `app.bsky.labeler.*` labeler service declaration record and views.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::Result;
use crate::lexicon::app_bsky::actor::ProfileView;
use crate::lexicon::com_atproto::label::{
    Label, LabelValue, LabelValueDefinition, RecordLabels,
};
use crate::lexicon::com_atproto::moderation::ModerationReasonType;
use crate::lexicon::{Validate, record_to_json_value};
use crate::syntax::{AtUri, Datetime, Nsid};

/// Published labeling policy values and custom definitions (`app.bsky.labeler.defs#labelerPolicies`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerPolicies {
    pub label_values: Vec<LabelValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_value_definitions: Option<Vec<LabelValueDefinition>>,
}

impl LabelerPolicies {
    pub fn validate(&self) -> Result<()> {
        if let Some(defs) = &self.label_value_definitions {
            for def in defs {
                def.validate()?;
            }
        }
        Ok(())
    }
}

impl Validate for LabelerPolicies {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Labeler service declaration record (`app.bsky.labeler.service`, rkey: `self`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerServiceRecord {
    pub policies: LabelerPolicies,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_types: Option<Vec<ModerationReasonType>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_collections: Option<Vec<Nsid>>,
}

impl LabelerServiceRecord {
    pub const COLLECTION: &'static str = "app.bsky.labeler.service";
    pub const RKEY: &'static str = "self";

    pub fn validate(&self) -> Result<()> {
        self.policies.validate()?;
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for LabelerServiceRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Viewer state on a labeler service (`app.bsky.labeler.defs#labelerViewerState`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerViewerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<AtUri>,
}

/// Compact hydrated labeler service view (`app.bsky.labeler.defs#labelerView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerView {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub creator: ProfileView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<LabelerViewerState>,
    pub indexed_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
}

/// Detailed hydrated labeler service view (`app.bsky.labeler.defs#labelerViewDetailed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerViewDetailed {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub creator: ProfileView,
    pub policies: LabelerPolicies,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<LabelerViewerState>,
    pub indexed_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_types: Option<Vec<ModerationReasonType>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_collections: Option<Vec<Nsid>>,
}
