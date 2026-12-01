//! `app.bsky.graph.*` follow, block, list, listitem, listblock, starterpack, verification & views.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::actor::{ProfileView, ProfileViewBasic};
use crate::lexicon::app_bsky::feed::GeneratorView;
use crate::lexicon::app_bsky::richtext::Facet;
use crate::lexicon::com_atproto::label::{Label, RecordLabels};
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::{
    Validate, record_to_json_value, validate_blob, validate_opt_text, validate_req_text,
};
use crate::repo::BlobRef;
use crate::richtext::validate_facets;
use crate::syntax::{AtIdentifier, AtUri, Datetime, Did, Handle};

/// Canonical `app.bsky.graph.defs#listPurpose` tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListPurpose {
    #[serde(rename = "app.bsky.graph.defs#modlist")]
    ModList,
    #[serde(rename = "app.bsky.graph.defs#curatelist")]
    CurateList,
    #[serde(rename = "app.bsky.graph.defs#referencelist")]
    ReferenceList,
}

/// Follow record (`app.bsky.graph.follow`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowRecord {
    pub subject: Did,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<StrongRef>,
}

impl FollowRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.follow";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Block record (`app.bsky.graph.block`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockRecord {
    pub subject: Did,
    pub created_at: Datetime,
}

impl BlockRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.block";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Curated, moderation, or reference list record (`app.bsky.graph.list`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecord {
    pub purpose: ListPurpose,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_facets: Option<Vec<Facet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    pub created_at: Datetime,
}

impl ListRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.list";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = ListRecord::COLLECTION;
        validate_req_text(SCHEMA, "name", &self.name, 64, 64)?;
        validate_opt_text(SCHEMA, "description", self.description.as_deref(), 3_000, 300)?;
        if let (Some(desc), Some(facets)) = (&self.description, &self.description_facets) {
            validate_facets(desc, facets)
                .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("descriptionFacets: {e}")))?;
        }
        if let Some(avatar) = &self.avatar {
            validate_blob(
                SCHEMA,
                "avatar",
                avatar,
                1_000_000,
                &["image/png", "image/jpeg"],
            )?;
        }
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for ListRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// List membership record (`app.bsky.graph.listitem`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListItemRecord {
    pub subject: Did,
    pub list: AtUri,
    pub created_at: Datetime,
}

impl ListItemRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.listitem";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Moderation list subscription block record (`app.bsky.graph.listblock`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListBlockRecord {
    pub subject: AtUri,
    pub created_at: Datetime,
}

impl ListBlockRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.listblock";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Feed item embedded inside a Starter Pack (`app.bsky.graph.starterpack#feedItem`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterPackFeedItem {
    pub uri: AtUri,
}

/// Starter Pack record (`app.bsky.graph.starterpack`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterPackRecord {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_facets: Option<Vec<Facet>>,
    pub list: AtUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeds: Option<Vec<StarterPackFeedItem>>,
    pub created_at: Datetime,
}

impl StarterPackRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.starterpack";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = StarterPackRecord::COLLECTION;
        validate_req_text(SCHEMA, "name", &self.name, 500, 50)?;
        validate_opt_text(SCHEMA, "description", self.description.as_deref(), 3_000, 300)?;
        if let (Some(desc), Some(facets)) = (&self.description, &self.description_facets) {
            validate_facets(desc, facets)
                .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("descriptionFacets: {e}")))?;
        }
        if let Some(feeds) = &self.feeds
            && feeds.len() > 3
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("starterpack feeds count {} exceeds max 3", feeds.len()),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for StarterPackRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Trusted verifier attestation record (`app.bsky.graph.verification`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecord {
    pub subject: Did,
    pub handle: Handle,
    pub display_name: String,
    pub created_at: Datetime,
}

impl VerificationRecord {
    pub const COLLECTION: &'static str = "app.bsky.graph.verification";

    pub fn validate(&self) -> Result<()> {
        validate_req_text(Self::COLLECTION, "displayName", &self.display_name, 640, 64)
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for VerificationRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Viewer state on a list (`app.bsky.graph.defs#listViewerState`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListViewerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<AtUri>,
}

/// Compact list view (`app.bsky.graph.defs#listViewBasic`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListViewBasic {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub name: String,
    pub purpose: ListPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_item_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ListViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_at: Option<Datetime>,
}

/// Full hydrated list view (`app.bsky.graph.defs#listView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListView {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub creator: ProfileView,
    pub name: String,
    pub purpose: ListPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_facets: Option<Vec<Facet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_item_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ListViewerState>,
    pub indexed_at: Datetime,
}

/// Hydrated list item view (`app.bsky.graph.defs#listItemView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListItemView {
    pub uri: AtUri,
    pub subject: ProfileView,
}

/// Compact Starter Pack view (`app.bsky.graph.defs#starterPackViewBasic`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterPackViewBasic {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub record: serde_json::Value,
    pub creator: ProfileViewBasic,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_item_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_week_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_all_time_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    pub indexed_at: Datetime,
}

/// Detailed Starter Pack view (`app.bsky.graph.defs#starterPackView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterPackView {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub record: serde_json::Value,
    pub creator: ProfileViewBasic,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<ListViewBasic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_items_sample: Option<Vec<ListItemView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeds: Option<Vec<GeneratorView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_week_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_all_time_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    pub indexed_at: Datetime,
}

/// Pairwise actor relationship (`app.bsky.graph.defs#relationship`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Relationship {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub following: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followed_by: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_by_list: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by_list: Option<AtUri>,
}

/// Missing actor tombstone (`app.bsky.graph.defs#notFoundActor`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotFoundActor {
    pub actor: AtIdentifier,
    pub not_found: bool,
}

/// Union item returned by `app.bsky.graph.getRelationships`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum RelationshipResult {
    #[serde(rename = "app.bsky.graph.defs#relationship")]
    Relationship(Relationship),
    #[serde(rename = "app.bsky.graph.defs#notFoundActor")]
    NotFoundActor(NotFoundActor),
}
