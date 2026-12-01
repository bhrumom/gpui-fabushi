//! `tools.ozone.server.*` Ozone server capabilities and configuration schemas.

use serde::{Deserialize, Serialize};

use crate::lexicon::tools_ozone::team::TeamRole;
use crate::syntax::Did;

/// External service URL configuration (`tools.ozone.server.getConfig#serviceConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Authenticated viewer role configuration (`tools.ozone.server.getConfig#viewerConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TeamRole>,
}

/// Output of `tools.ozone.server.getConfig` / `getCapabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetCapabilitiesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appview: Option<ServiceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pds: Option<ServiceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_divert: Option<ServiceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ServiceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ViewerConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_did: Option<Did>,
}
