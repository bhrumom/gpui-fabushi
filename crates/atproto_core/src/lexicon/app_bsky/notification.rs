//! `app.bsky.notification.*` notifications (all 13 reasons), grouping, unread counts & declarations.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::actor::ProfileView;
use crate::lexicon::com_atproto::label::Label;
use crate::lexicon::{Validate, record_to_json_value};
use crate::syntax::{AtUri, Datetime};

/// All 13 canonical Bluesky notification reasons (plus forward-compatible `Other`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NotificationReason {
    Like,
    Repost,
    Follow,
    Mention,
    Reply,
    Quote,
    StarterpackJoined,
    Verified,
    Unverified,
    LikeViaRepost,
    RepostViaRepost,
    SubscribedPost,
    ContactMatch,
    Other(String),
}

impl NotificationReason {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Like => "like",
            Self::Repost => "repost",
            Self::Follow => "follow",
            Self::Mention => "mention",
            Self::Reply => "reply",
            Self::Quote => "quote",
            Self::StarterpackJoined => "starterpack-joined",
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::LikeViaRepost => "like-via-repost",
            Self::RepostViaRepost => "repost-via-repost",
            Self::SubscribedPost => "subscribed-post",
            Self::ContactMatch => "contact-match",
            Self::Other(s) => s.as_str(),
        }
    }

    pub fn from_reason(s: &str) -> Self {
        match s {
            "like" => Self::Like,
            "repost" => Self::Repost,
            "follow" => Self::Follow,
            "mention" => Self::Mention,
            "reply" => Self::Reply,
            "quote" => Self::Quote,
            "starterpack-joined" => Self::StarterpackJoined,
            "verified" => Self::Verified,
            "unverified" => Self::Unverified,
            "like-via-repost" => Self::LikeViaRepost,
            "repost-via-repost" => Self::RepostViaRepost,
            "subscribed-post" => Self::SubscribedPost,
            "contact-match" => Self::ContactMatch,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl fmt::Display for NotificationReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for NotificationReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for NotificationReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_reason(&s))
    }
}

/// Single hydrated notification (`app.bsky.notification.listNotifications#notification`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub author: ProfileView,
    pub reason: NotificationReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_subject: Option<AtUri>,
    pub record: serde_json::Value,
    pub is_read: bool,
    pub indexed_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
}

/// Grouped notification cluster (`app.bsky.notification.getGroupedNotifications#groupedNotification`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupedNotification {
    pub key: String,
    pub reason: NotificationReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_subject: Option<AtUri>,
    pub notifications: Vec<Notification>,
    pub is_read: bool,
    pub indexed_at: Datetime,
}

/// Output of `app.bsky.notification.listNotifications`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListNotificationsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub notifications: Vec<Notification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<Datetime>,
}

/// Output of `app.bsky.notification.getUnreadCount`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetUnreadCountOutput {
    pub count: u64,
}

/// Input of `app.bsky.notification.updateSeen`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSeenInput {
    pub seen_at: Datetime,
}

/// Activity subscription policy record (`app.bsky.notification.declaration`, rkey: `self`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDeclarationRecord {
    pub allow_subscriptions: String,
}

impl NotificationDeclarationRecord {
    pub const COLLECTION: &'static str = "app.bsky.notification.declaration";
    pub const RKEY: &'static str = "self";

    pub fn validate(&self) -> Result<()> {
        if !matches!(
            self.allow_subscriptions.as_str(),
            "followers" | "mutuals" | "none"
        ) {
            return Err(AtprotoError::lexicon(
                Self::COLLECTION,
                format!(
                    "invalid allowSubscriptions '{}' (expected 'followers', 'mutuals', or 'none')",
                    self.allow_subscriptions
                ),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for NotificationDeclarationRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}
