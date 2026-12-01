//! Local Ozone view structs, query filters, and subject/event helpers.

use serde::{Deserialize, Serialize};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::label::Label;
use atproto_core::lexicon::tools_ozone::moderation::{
    ModEvent, OzoneSubject, SubjectReviewState, SubjectStatusView,
};
use atproto_core::syntax::{AtUri, Datetime, Did, Handle};

/// Moderation status wrapper embedded inside Ozone repo & record views.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModerationDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_status: Option<SubjectStatusView>,
}

/// Summary repository view (`tools.ozone.moderation.defs#repoView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoView {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub related_records: Vec<serde_json::Value>,
    pub indexed_at: Datetime,
    pub moderation: ModerationDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated_at: Option<Datetime>,
}

/// Detailed repository view (`tools.ozone.moderation.defs#repoViewDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoViewDetail {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub related_records: Vec<serde_json::Value>,
    pub indexed_at: Datetime,
    pub moderation: ModerationDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_confirmed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated_at: Option<Datetime>,
}

/// Detailed record view (`tools.ozone.moderation.defs#recordViewDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordViewDetail {
    pub uri: AtUri,
    #[serde(with = "atproto_core::cid::cid_as_string")]
    pub cid: CidV1,
    pub value: serde_json::Value,
    pub blobs: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    pub indexed_at: Datetime,
    pub moderation: ModerationDetail,
    pub repo: RepoView,
}

/// Output of `tools.ozone.moderation.searchRepos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchReposOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub repos: Vec<RepoView>,
}

/// Filter parameters for `tools.ozone.moderation.queryEvents`.
#[derive(Clone, Debug, Default)]
pub struct QueryEventsFilter {
    pub subject: Option<String>,
    pub types: Vec<String>,
    pub created_by: Option<Did>,
    pub sort_asc: bool,
    pub has_comment: Option<bool>,
    pub limit: usize,
    pub cursor: Option<i64>,
}

/// Filter parameters for `tools.ozone.moderation.queryStatuses`.
#[derive(Clone, Debug, Default)]
pub struct QueryStatusesFilter {
    pub subject: Option<String>,
    pub review_state: Option<SubjectReviewState>,
    pub takendown: Option<bool>,
    pub appealed: Option<bool>,
    pub tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub min_priority_score: Option<u32>,
    pub only_muted: Option<bool>,
    pub limit: usize,
    pub cursor: Option<i64>,
}

/// Snapshot metadata persisted for repo lookup & search.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSnapshot {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub indexed_at: Datetime,
    #[serde(default)]
    pub related_records: Vec<serde_json::Value>,
}

/// Snapshot metadata persisted for record lookup (`getRecord`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordSnapshot {
    pub uri: AtUri,
    #[serde(with = "atproto_core::cid::cid_as_string")]
    pub cid: CidV1,
    pub did: Did,
    pub collection: String,
    pub rkey: String,
    pub record: serde_json::Value,
    pub indexed_at: Datetime,
}

/// Canonical string key identifying an [`OzoneSubject`] in SQLite.
pub fn subject_key(subject: &OzoneSubject) -> String {
    match subject {
        OzoneSubject::RepoRef { did } => did.as_str().to_owned(),
        OzoneSubject::StrongRef(sr) => sr.uri.as_str().to_owned(),
    }
}

/// Extracts the subject DID from either a `RepoRef` or `StrongRef` AT-URI authority.
pub fn subject_did(subject: &OzoneSubject) -> Option<Did> {
    match subject {
        OzoneSubject::RepoRef { did } => Some(did.clone()),
        OzoneSubject::StrongRef(sr) => sr.uri.authority().as_did().cloned(),
    }
}

/// Extracts the optional CID from a `StrongRef` subject.
pub fn subject_cid(subject: &OzoneSubject) -> Option<CidV1> {
    match subject {
        OzoneSubject::RepoRef { .. } => None,
        OzoneSubject::StrongRef(sr) => Some(sr.cid),
    }
}

/// Returns the canonical Lexicon `$type` string for a [`ModEvent`].
pub fn mod_event_type_str(event: &ModEvent) -> &'static str {
    match event {
        ModEvent::Takedown(_) => "tools.ozone.moderation.defs#modEventTakedown",
        ModEvent::ReverseTakedown(_) => "tools.ozone.moderation.defs#modEventReverseTakedown",
        ModEvent::Comment(_) => "tools.ozone.moderation.defs#modEventComment",
        ModEvent::Report(_) => "tools.ozone.moderation.defs#modEventReport",
        ModEvent::Label(_) => "tools.ozone.moderation.defs#modEventLabel",
        ModEvent::Acknowledge(_) => "tools.ozone.moderation.defs#modEventAcknowledge",
        ModEvent::Escalate(_) => "tools.ozone.moderation.defs#modEventEscalate",
        ModEvent::Mute(_) => "tools.ozone.moderation.defs#modEventMute",
        ModEvent::Unmute(_) => "tools.ozone.moderation.defs#modEventUnmute",
        ModEvent::MuteReporter(_) => "tools.ozone.moderation.defs#modEventMuteReporter",
        ModEvent::UnmuteReporter(_) => "tools.ozone.moderation.defs#modEventUnmuteReporter",
        ModEvent::Email(_) => "tools.ozone.moderation.defs#modEventEmail",
        ModEvent::ResolveAppeal(_) => "tools.ozone.moderation.defs#modEventResolveAppeal",
        ModEvent::Divert(_) => "tools.ozone.moderation.defs#modEventDivert",
        ModEvent::Tag(_) => "tools.ozone.moderation.defs#modEventTag",
        ModEvent::PriorityScore(_) => "tools.ozone.moderation.defs#modEventPriorityScore",
    }
}

/// Returns the canonical Lexicon string for a [`SubjectReviewState`].
pub fn review_state_to_str(state: SubjectReviewState) -> &'static str {
    match state {
        SubjectReviewState::ReviewOpen => "tools.ozone.moderation.defs#reviewOpen",
        SubjectReviewState::ReviewEscalated => "tools.ozone.moderation.defs#reviewEscalated",
        SubjectReviewState::ReviewClosed => "tools.ozone.moderation.defs#reviewClosed",
        SubjectReviewState::ReviewNone => "tools.ozone.moderation.defs#reviewNone",
    }
}

/// Parses a Lexicon string into [`SubjectReviewState`].
pub fn parse_review_state(s: &str) -> Option<SubjectReviewState> {
    match s {
        "tools.ozone.moderation.defs#reviewOpen" | "reviewOpen" => {
            Some(SubjectReviewState::ReviewOpen)
        }
        "tools.ozone.moderation.defs#reviewEscalated" | "reviewEscalated" => {
            Some(SubjectReviewState::ReviewEscalated)
        }
        "tools.ozone.moderation.defs#reviewClosed" | "reviewClosed" => {
            Some(SubjectReviewState::ReviewClosed)
        }
        "tools.ozone.moderation.defs#reviewNone" | "reviewNone" => {
            Some(SubjectReviewState::ReviewNone)
        }
        _ => None,
    }
}
