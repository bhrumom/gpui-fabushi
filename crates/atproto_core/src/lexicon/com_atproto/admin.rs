//! `com.atproto.admin.*` PDS account administration Lexicons.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::com_atproto::server::InviteCode;
use crate::syntax::{AtUri, Datetime, Did, Handle};

/// Status flag attribute (`com.atproto.admin.defs#statusAttr`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusAttr {
    pub applied: bool,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// Threat signature attached to an account view (`com.atproto.admin.defs#threatSignature`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreatSignature {
    pub property: String,
    pub value: String,
}

/// Detailed administrative view of a PDS account (`com.atproto.admin.defs#accountView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_records: Option<Vec<serde_json::Value>>,
    pub indexed_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited_by: Option<InviteCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites: Option<Vec<InviteCode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_confirmed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threat_signatures: Option<Vec<ThreatSignature>>,
}

/// Subject union for `com.atproto.admin.updateSubjectStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum AdminSubject {
    #[serde(rename = "com.atproto.admin.defs#repoRef")]
    RepoRef { did: Did },
    #[serde(rename = "com.atproto.repo.strongRef")]
    StrongRef(StrongRef),
    #[serde(rename = "com.atproto.admin.defs#repoBlobRef", rename_all = "camelCase")]
    RepoBlobRef {
        did: Did,
        #[serde(with = "crate::cid::cid_as_string")]
        cid: CidV1,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record_uri: Option<AtUri>,
    },
}

/// Input of `com.atproto.admin.updateSubjectStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubjectStatusInput {
    pub subject: AdminSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takedown: Option<StatusAttr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deactivated: Option<StatusAttr>,
}

/// Output of `com.atproto.admin.updateSubjectStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubjectStatusOutput {
    pub subject: AdminSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takedown: Option<StatusAttr>,
}

/// Input of `com.atproto.admin.disableAccountInvites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisableAccountInvitesInput {
    pub account: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Input of `com.atproto.admin.sendEmail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendEmailInput {
    pub recipient_did: Did,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub sender_did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// Output of `com.atproto.admin.sendEmail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendEmailOutput {
    pub sent: bool,
}

/// Input of `com.atproto.admin.deleteAccount`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAccountInput {
    pub did: Did,
}
