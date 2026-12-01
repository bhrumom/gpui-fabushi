//! `tools.ozone.team.*` 4-tier Ozone RBAC roles and team member management schemas.

use serde::{Deserialize, Serialize};

use crate::lexicon::app_bsky::actor::ProfileViewDetailed;
use crate::syntax::{Datetime, Did};

/// 4-tier Ozone team RBAC roles (`tools.ozone.team.defs#role*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TeamRole {
    #[serde(rename = "tools.ozone.team.defs#roleAdmin")]
    RoleAdmin,
    #[serde(rename = "tools.ozone.team.defs#roleModerator")]
    RoleModerator,
    #[serde(rename = "tools.ozone.team.defs#roleTriage")]
    RoleTriage,
    #[serde(rename = "tools.ozone.team.defs#roleVerifier")]
    RoleVerifier,
}

impl TeamRole {
    /// Returns the canonical Lexicon role token string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RoleAdmin => "tools.ozone.team.defs#roleAdmin",
            Self::RoleModerator => "tools.ozone.team.defs#roleModerator",
            Self::RoleTriage => "tools.ozone.team.defs#roleTriage",
            Self::RoleVerifier => "tools.ozone.team.defs#roleVerifier",
        }
    }
}

/// Ozone moderation team member record (`tools.ozone.team.defs#member`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileViewDetailed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_by: Option<Did>,
    pub role: TeamRole,
}

/// Input of `tools.ozone.team.addMember`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddMemberInput {
    pub did: Did,
    pub role: TeamRole,
}

/// Input of `tools.ozone.team.updateMember`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMemberInput {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TeamRole>,
}

/// Input of `tools.ozone.team.deleteMember`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteMemberInput {
    pub did: Did,
}

/// Output of `tools.ozone.team.listMembers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMembersOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub members: Vec<TeamMember>,
}
