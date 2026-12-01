//! `app.bsky.unspecced.*` trending topics, trends, and service configuration schemas.

use serde::{Deserialize, Serialize};

use crate::lexicon::app_bsky::actor::ProfileViewBasic;
use crate::syntax::{Datetime, Did};

/// Trending topic summary (`app.bsky.unspecced.defs#trendingTopic`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendingTopic {
    pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub link: String,
}

/// Detailed trend item (`app.bsky.unspecced.defs#trendView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendView {
    pub topic: String,
    pub display_name: String,
    pub link: String,
    pub started_at: Datetime,
    pub post_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub actors: Vec<ProfileViewBasic>,
}

/// Output of `app.bsky.unspecced.getTrends`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTrendsOutput {
    pub trends: Vec<TrendView>,
}

/// Live-now domain whitelist entry (`app.bsky.unspecced.getConfig#liveNowConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveNowConfig {
    pub did: Did,
    pub domains: Vec<String>,
}

/// Output of `app.bsky.unspecced.getConfig`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetConfigOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_email_confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_now: Option<Vec<LiveNowConfig>>,
}
