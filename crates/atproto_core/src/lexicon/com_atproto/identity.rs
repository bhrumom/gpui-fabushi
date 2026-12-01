//! `com.atproto.identity.*` handle resolution and DID credential Lexicons.

use serde::{Deserialize, Serialize};

use crate::syntax::{Did, Handle};

/// Output of `com.atproto.identity.resolveHandle`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveHandleOutput {
    pub did: Did,
}

/// Input of `com.atproto.identity.updateHandle`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateHandleInput {
    pub handle: Handle,
}

/// Output of `com.atproto.identity.getRecommendedDidCredentials`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRecommendedDidCredentialsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also_known_as: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_methods: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<serde_json::Value>,
}
