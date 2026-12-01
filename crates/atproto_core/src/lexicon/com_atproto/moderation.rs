//! `com.atproto.moderation.*` report creation and canonical moderation reason tokens.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Result;
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::{Validate, validate_opt_text};
use crate::syntax::{Datetime, Did};

/// Canonical moderation reason tokens (`com.atproto.moderation.defs#reasonType` + Ozone extensions).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ModerationReasonType {
    ReasonSpam,
    ReasonViolation,
    ReasonMisleading,
    ReasonSexual,
    ReasonRude,
    ReasonOther,
    ReasonAppeal,
    /// Official 2026 Ozone token for undisclosed/misleading automated bot accounts.
    ReasonMisleadingBot,
    /// Forward-compatible custom or newer `tools.ozone.report.defs#*` token.
    Other(String),
}

impl ModerationReasonType {
    /// Returns the exact ATProto Lexicon token string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::ReasonSpam => "com.atproto.moderation.defs#reasonSpam",
            Self::ReasonViolation => "com.atproto.moderation.defs#reasonViolation",
            Self::ReasonMisleading => "com.atproto.moderation.defs#reasonMisleading",
            Self::ReasonSexual => "com.atproto.moderation.defs#reasonSexual",
            Self::ReasonRude => "com.atproto.moderation.defs#reasonRude",
            Self::ReasonOther => "com.atproto.moderation.defs#reasonOther",
            Self::ReasonAppeal => "com.atproto.moderation.defs#reasonAppeal",
            Self::ReasonMisleadingBot => "tools.ozone.report.defs#reasonMisleadingBot",
            Self::Other(s) => s.as_str(),
        }
    }

    /// Parses a Lexicon moderation reason token string.
    pub fn from_token(s: &str) -> Self {
        match s {
            "com.atproto.moderation.defs#reasonSpam" | "reasonSpam" => Self::ReasonSpam,
            "com.atproto.moderation.defs#reasonViolation" | "reasonViolation" => {
                Self::ReasonViolation
            }
            "com.atproto.moderation.defs#reasonMisleading" | "reasonMisleading" => {
                Self::ReasonMisleading
            }
            "com.atproto.moderation.defs#reasonSexual" | "reasonSexual" => Self::ReasonSexual,
            "com.atproto.moderation.defs#reasonRude" | "reasonRude" => Self::ReasonRude,
            "com.atproto.moderation.defs#reasonOther" | "reasonOther" => Self::ReasonOther,
            "com.atproto.moderation.defs#reasonAppeal" | "reasonAppeal" => Self::ReasonAppeal,
            "tools.ozone.report.defs#reasonMisleadingBot" | "reasonMisleadingBot" => {
                Self::ReasonMisleadingBot
            }
            other => Self::Other(other.to_owned()),
        }
    }
}

impl fmt::Display for ModerationReasonType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ModerationReasonType {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ModerationReasonType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_token(&s))
    }
}

/// Subject of a moderation report (`com.atproto.admin.defs#repoRef` or `com.atproto.repo.strongRef`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ReportSubject {
    #[serde(rename = "com.atproto.admin.defs#repoRef")]
    RepoRef { did: Did },
    #[serde(rename = "com.atproto.repo.strongRef")]
    StrongRef(StrongRef),
}

/// Input of `com.atproto.moderation.createReport`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReportInput {
    pub reason_type: ModerationReasonType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub subject: ReportSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_tool: Option<serde_json::Value>,
}

impl CreateReportInput {
    pub fn validate(&self) -> Result<()> {
        validate_opt_text(
            "com.atproto.moderation.createReport",
            "reason",
            self.reason.as_deref(),
            20_000,
            2_000,
        )
    }
}

impl Validate for CreateReportInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `com.atproto.moderation.createReport`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReportOutput {
    pub id: i64,
    pub reason_type: ModerationReasonType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub subject: ReportSubject,
    pub reported_by: Did,
    pub created_at: Datetime,
}
