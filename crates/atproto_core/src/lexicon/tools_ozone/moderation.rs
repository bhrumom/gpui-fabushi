//! `tools.ozone.moderation.*` moderation events, subject review states, and queue XRPC schemas.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::lexicon::com_atproto::moderation::ModerationReasonType;
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::syntax::{Datetime, Did, Handle};

/// Canonical Ozone review queue status (`tools.ozone.moderation.defs#subjectReviewState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubjectReviewState {
    #[serde(rename = "tools.ozone.moderation.defs#reviewOpen")]
    ReviewOpen,
    #[serde(rename = "tools.ozone.moderation.defs#reviewEscalated")]
    ReviewEscalated,
    #[serde(rename = "tools.ozone.moderation.defs#reviewClosed")]
    ReviewClosed,
    #[serde(rename = "tools.ozone.moderation.defs#reviewNone")]
    ReviewNone,
}

/// Metadata describing an automated or UI tool that emitted a moderation event (`#modTool`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

/// 1. `tools.ozone.moderation.defs#modEventTakedown`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventTakedown {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_in_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledge_account_subjects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_services: Option<Vec<String>>,
}

/// 2. `tools.ozone.moderation.defs#modEventReverseTakedown`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventReverseTakedown {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_services: Option<Vec<String>>,
}

/// 3. `tools.ozone.moderation.defs#modEventComment`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticky: Option<bool>,
}

/// 4. `tools.ozone.moderation.defs#modEventReport`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_reporter_muted: Option<bool>,
    pub report_type: ModerationReasonType,
}

/// 5. `tools.ozone.moderation.defs#modEventLabel`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventLabel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub create_label_vals: Vec<String>,
    pub negate_label_vals: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_in_hours: Option<u64>,
}

/// 6. `tools.ozone.moderation.defs#modEventAcknowledge`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventAcknowledge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledge_account_subjects: Option<bool>,
}

/// 7. `tools.ozone.moderation.defs#modEventEscalate`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventEscalate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 8. `tools.ozone.moderation.defs#modEventMute`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventMute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub duration_in_hours: u64,
}

/// 9. `tools.ozone.moderation.defs#modEventUnmute`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventUnmute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 10. `tools.ozone.moderation.defs#modEventMuteReporter`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventMuteReporter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_in_hours: Option<u64>,
}

/// 11. `tools.ozone.moderation.defs#modEventUnmuteReporter`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventUnmuteReporter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 12. `tools.ozone.moderation.defs#modEventEmail`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventEmail {
    pub subject_line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_delivered: Option<bool>,
}

/// 13. `tools.ozone.moderation.defs#modEventResolveAppeal`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventResolveAppeal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 14. `tools.ozone.moderation.defs#modEventDivert`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventDivert {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 15. `tools.ozone.moderation.defs#modEventTag`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventTag {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 16. `tools.ozone.moderation.defs#modEventPriorityScore`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventPriorityScore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub score: u32,
}

/// Complete `tools.ozone.moderation.defs#modEvent*` discriminated union (all 16 event types).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ModEvent {
    #[serde(rename = "tools.ozone.moderation.defs#modEventTakedown")]
    Takedown(ModEventTakedown),
    #[serde(rename = "tools.ozone.moderation.defs#modEventReverseTakedown")]
    ReverseTakedown(ModEventReverseTakedown),
    #[serde(rename = "tools.ozone.moderation.defs#modEventComment")]
    Comment(ModEventComment),
    #[serde(rename = "tools.ozone.moderation.defs#modEventReport")]
    Report(ModEventReport),
    #[serde(rename = "tools.ozone.moderation.defs#modEventLabel")]
    Label(ModEventLabel),
    #[serde(rename = "tools.ozone.moderation.defs#modEventAcknowledge")]
    Acknowledge(ModEventAcknowledge),
    #[serde(rename = "tools.ozone.moderation.defs#modEventEscalate")]
    Escalate(ModEventEscalate),
    #[serde(rename = "tools.ozone.moderation.defs#modEventMute")]
    Mute(ModEventMute),
    #[serde(rename = "tools.ozone.moderation.defs#modEventUnmute")]
    Unmute(ModEventUnmute),
    #[serde(rename = "tools.ozone.moderation.defs#modEventMuteReporter")]
    MuteReporter(ModEventMuteReporter),
    #[serde(rename = "tools.ozone.moderation.defs#modEventUnmuteReporter")]
    UnmuteReporter(ModEventUnmuteReporter),
    #[serde(rename = "tools.ozone.moderation.defs#modEventEmail")]
    Email(ModEventEmail),
    #[serde(rename = "tools.ozone.moderation.defs#modEventResolveAppeal")]
    ResolveAppeal(ModEventResolveAppeal),
    #[serde(rename = "tools.ozone.moderation.defs#modEventDivert")]
    Divert(ModEventDivert),
    #[serde(rename = "tools.ozone.moderation.defs#modEventTag")]
    Tag(ModEventTag),
    #[serde(rename = "tools.ozone.moderation.defs#modEventPriorityScore")]
    PriorityScore(ModEventPriorityScore),
}

impl ModEvent {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "tools.ozone.moderation.defs#modEvent";
        match self {
            Self::PriorityScore(ps) if ps.score > 100 => Err(AtprotoError::lexicon(
                SCHEMA,
                format!("priority score {} must be in 0..=100", ps.score),
            )),
            Self::Email(em) if em.subject_line.trim().is_empty() => Err(AtprotoError::lexicon(
                SCHEMA,
                "modEventEmail subjectLine must not be empty",
            )),
            Self::Label(lbl)
                if lbl.create_label_vals.is_empty() && lbl.negate_label_vals.is_empty() =>
            {
                Err(AtprotoError::lexicon(
                    SCHEMA,
                    "modEventLabel must create or negate at least one label value",
                ))
            }
            _ => Ok(()),
        }
    }
}

impl Validate for ModEvent {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Subject union for Ozone moderation statuses and events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum OzoneSubject {
    #[serde(rename = "com.atproto.admin.defs#repoRef")]
    RepoRef { did: Did },
    #[serde(rename = "com.atproto.repo.strongRef")]
    StrongRef(StrongRef),
}

/// Moderation queue subject status view (`tools.ozone.moderation.defs#subjectStatusView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectStatusView {
    pub id: i64,
    pub subject: OzoneSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosting: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_blob_cids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_repo_handle: Option<Handle>,
    pub updated_at: Datetime,
    pub created_at: Datetime,
    pub review_state: SubjectReviewState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_score: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_until: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_reporting_until: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_by: Option<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reported_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_appealed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takendown: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appealed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_until: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_stats: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_stats: Option<serde_json::Value>,
}

/// Moderation event ledger item (`tools.ozone.moderation.defs#modEventView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventView {
    pub id: i64,
    pub event: ModEvent,
    pub subject: OzoneSubject,
    pub subject_blob_cids: Vec<String>,
    pub created_by: Did,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_handle: Option<Handle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_handle: Option<Handle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_tool: Option<ModTool>,
}

/// Detailed moderation event ledger item (`tools.ozone.moderation.defs#modEventViewDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModEventViewDetail {
    pub id: i64,
    pub event: ModEvent,
    pub subject: serde_json::Value,
    pub subject_blobs: Vec<serde_json::Value>,
    pub created_by: Did,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_tool: Option<ModTool>,
}

/// Input of `tools.ozone.moderation.emitEvent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmitEventInput {
    pub event: ModEvent,
    pub subject: OzoneSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_blob_cids: Option<Vec<String>>,
    pub created_by: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_tool: Option<ModTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
}

impl EmitEventInput {
    pub fn validate(&self) -> Result<()> {
        self.event.validate()
    }
}

impl Validate for EmitEventInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `tools.ozone.moderation.queryEvents`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryEventsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub events: Vec<ModEventView>,
}

/// Output of `tools.ozone.moderation.queryStatuses`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryStatusesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub subject_statuses: Vec<SubjectStatusView>,
}
