//! `com.atproto.server.*` account, session, app password, invite, and service-auth Lexicons.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::syntax::{Datetime, Did, Handle, Tid};

/// Account lifecycle status reported by PDS sessions and sync events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountStatus {
    Takendown,
    Suspended,
    Deactivated,
    Throttled,
    Deleted,
}

/// Optional legal policy links published in `com.atproto.server.describeServer`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerLinks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms_of_service: Option<String>,
}

/// Optional operator contact info published in `com.atproto.server.describeServer`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerContact {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// Output of `com.atproto.server.describeServer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeServerOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code_required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_verification_required: Option<bool>,
    pub available_user_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<ServerLinks>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<ServerContact>,
    pub did: Did,
}

/// Input of `com.atproto.server.createAccount`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAccountInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did: Option<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plc_op: Option<serde_json::Value>,
}

impl CreateAccountInput {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.server.createAccount";
        if let Some(pwd) = &self.password
            && pwd.is_empty()
        {
            return Err(AtprotoError::lexicon(SCHEMA, "password must not be empty"));
        }
        Ok(())
    }
}

impl Validate for CreateAccountInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `com.atproto.server.createAccount`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAccountOutput {
    pub access_jwt: String,
    pub refresh_jwt: String,
    pub handle: Handle,
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did_doc: Option<serde_json::Value>,
}

/// Input of `com.atproto.server.createSession`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionInput {
    pub identifier: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_factor_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_takendown: Option<bool>,
}

impl CreateSessionInput {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.server.createSession";
        if self.identifier.trim().is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "identifier must not be empty"));
        }
        if self.password.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "password must not be empty"));
        }
        Ok(())
    }
}

impl Validate for CreateSessionInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `com.atproto.server.createSession`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionOutput {
    pub access_jwt: String,
    pub refresh_jwt: String,
    pub handle: Handle,
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did_doc: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_auth_factor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// Output of `com.atproto.server.refreshSession`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshSessionOutput {
    pub access_jwt: String,
    pub refresh_jwt: String,
    pub handle: Handle,
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did_doc: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// Output of `com.atproto.server.getSession`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionOutput {
    pub handle: Handle,
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_auth_factor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did_doc: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// Input of `com.atproto.server.createAppPassword`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAppPasswordInput {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileged: Option<bool>,
}

impl CreateAppPasswordInput {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.server.createAppPassword";
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "app password name must be 1..=128 bytes",
            ));
        }
        Ok(())
    }
}

impl Validate for CreateAppPasswordInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// App password metadata returned by `createAppPassword` (with `password`) and `listAppPasswords` (without `password`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPassword {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileged: Option<bool>,
}

/// Output of `com.atproto.server.listAppPasswords`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAppPasswordsOutput {
    pub passwords: Vec<AppPassword>,
}

/// Input of `com.atproto.server.revokeAppPassword`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeAppPasswordInput {
    pub name: String,
}

/// Output of `com.atproto.server.getServiceAuth`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetServiceAuthOutput {
    pub token: String,
}

/// Output of `com.atproto.server.checkAccountStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckAccountStatusOutput {
    pub activated: bool,
    pub valid_did: bool,
    #[serde(with = "crate::cid::cid_as_string")]
    pub repo_commit: CidV1,
    pub repo_rev: Tid,
    pub repo_blocks: u64,
    pub indexed_records: u64,
    pub private_state_values: u64,
    pub expected_blobs: u64,
    pub imported_blobs: u64,
}

/// Usage record for an invite code (`com.atproto.server.defs#inviteCodeUse`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteCodeUse {
    pub used_by: Did,
    pub used_at: Datetime,
}

/// Invite code metadata (`com.atproto.server.defs#inviteCode`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteCode {
    pub code: String,
    pub available: u64,
    pub disabled: bool,
    pub for_account: String,
    pub created_by: String,
    pub created_at: Datetime,
    pub uses: Vec<InviteCodeUse>,
}

/// Input of `com.atproto.server.createInviteCode`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInviteCodeInput {
    pub use_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_account: Option<Did>,
}

/// Output of `com.atproto.server.createInviteCode`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInviteCodeOutput {
    pub code: String,
}
