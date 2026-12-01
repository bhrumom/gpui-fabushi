//! `app.bsky.actor.*` profile/status records, actor views, and all 16 `Preferences` variants.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::embed::{EmbedView, RecordEmbed};
use crate::lexicon::app_bsky::feed::{PostgateEmbeddingRule, ThreadgateAllowRule};
use crate::lexicon::app_bsky::graph::{ListViewBasic, StarterPackViewBasic};
use crate::lexicon::com_atproto::label::{Label, RecordLabels};
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::{
    Validate, record_to_json_value, validate_blob, validate_opt_text, validate_uri_str,
};
use crate::repo::BlobRef;
use crate::richtext::{TAG_MAX_BYTES, TAG_MAX_GRAPHEMES, validate_text_limits};
use crate::syntax::{AtUri, Datetime, Did, Handle};

/// Maximum avatar/banner image blob size (`1,000,000` bytes).
pub const MAX_PROFILE_IMAGE_BYTES: u64 = 1_000_000;

/// Actor profile record (`app.bsky.actor.profile`, rkey: `self`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_via_starter_pack: Option<StrongRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_post: Option<StrongRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<StrongRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
}

impl ProfileRecord {
    pub const COLLECTION: &'static str = "app.bsky.actor.profile";
    pub const RKEY: &'static str = "self";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = ProfileRecord::COLLECTION;
        validate_opt_text(SCHEMA, "displayName", self.display_name.as_deref(), 640, 64)?;
        validate_opt_text(SCHEMA, "description", self.description.as_deref(), 2_560, 256)?;
        validate_opt_text(SCHEMA, "pronouns", self.pronouns.as_deref(), 200, 20)?;
        if let Some(website) = &self.website {
            validate_uri_str(SCHEMA, "website", website, 2_048)?;
        }
        if let Some(avatar) = &self.avatar {
            validate_blob(
                SCHEMA,
                "avatar",
                avatar,
                MAX_PROFILE_IMAGE_BYTES,
                &["image/png", "image/jpeg"],
            )?;
        }
        if let Some(banner) = &self.banner {
            validate_blob(
                SCHEMA,
                "banner",
                banner,
                MAX_PROFILE_IMAGE_BYTES,
                &["image/png", "image/jpeg"],
            )?;
        }
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        if let Some(links) = &self.links
            && links.len() > 10
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("profile links count {} exceeds max 10", links.len()),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for ProfileRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Live/ephemeral actor status record (`app.bsky.actor.status`, rkey: `self`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusRecord {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<RecordEmbed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_minutes: Option<u32>,
    pub created_at: Datetime,
}

impl StatusRecord {
    pub const COLLECTION: &'static str = "app.bsky.actor.status";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = StatusRecord::COLLECTION;
        if self.status.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "status must not be empty"));
        }
        if let Some(mins) = self.duration_minutes
            && mins == 0
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                "durationMinutes must be >= 1",
            ));
        }
        if let Some(embed) = &self.embed {
            embed.validate()?;
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for StatusRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Chat incoming policy (`app.bsky.actor.defs#profileAssociatedChat`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileAssociatedChat {
    pub allow_incoming: String,
}

/// Activity subscription policy (`app.bsky.actor.defs#profileAssociatedActivitySubscription`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileAssociatedActivitySubscription {
    pub allow_subscriptions: String,
}

/// Associated service counts/flags (`app.bsky.actor.defs#profileAssociated`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileAssociated {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedgens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_packs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labeler: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ProfileAssociatedChat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_subscription: Option<ProfileAssociatedActivitySubscription>,
}

/// Individual trusted verification badge entry (`app.bsky.actor.defs#verificationView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationView {
    pub issuer: Did,
    pub uri: AtUri,
    pub is_valid: bool,
    pub created_at: Datetime,
}

/// Aggregated account verification status (`app.bsky.actor.defs#verificationState`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationState {
    pub verifications: Vec<VerificationView>,
    pub verified_status: String,
    pub trusted_verifier_status: String,
}

/// Known mutual followers preview (`app.bsky.actor.defs#knownFollowers`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownFollowers {
    pub count: u64,
    pub followers: Vec<ProfileViewBasic>,
}

/// Viewer-specific relationship state for an actor (`app.bsky.actor.defs#viewerState`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActorViewerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_by_list: Option<Box<ListViewBasic>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_by_list: Option<Box<ListViewBasic>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub following: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followed_by: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_followers: Option<KnownFollowers>,
}

/// Hydrated actor status view (`app.bsky.actor.defs#statusView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    pub status: String,
    pub record: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<EmbedView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_active: Option<bool>,
}

/// Compact profile summary (`app.bsky.actor.defs#profileViewBasic`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileViewBasic {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated: Option<ProfileAssociated>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ActorViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusView>,
}

/// Standard profile view (`app.bsky.actor.defs#profileView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileView {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated: Option<ProfileAssociated>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ActorViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusView>,
}

/// Detailed profile view with counters and banner (`app.bsky.actor.defs#profileViewDetailed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileViewDetailed {
    pub did: Did,
    pub handle: Handle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followers_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posts_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated: Option<ProfileAssociated>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_via_starter_pack: Option<Box<StarterPackViewBasic>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ActorViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_post: Option<StrongRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusView>,
}

/// 1. `app.bsky.actor.defs#adultContentPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdultContentPref {
    pub enabled: bool,
}

/// 2. `app.bsky.actor.defs#contentLabelPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentLabelPref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labeler_did: Option<Did>,
    pub label: String,
    /// `"ignore"`, `"show"`, `"warn"`, or `"hide"`.
    pub visibility: String,
}

/// 3. `app.bsky.actor.defs#savedFeedsPref` (legacy v1)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFeedsPref {
    pub pinned: Vec<AtUri>,
    pub saved: Vec<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_index: Option<i64>,
}

/// Single saved feed entry in `SavedFeedsPrefV2` (`app.bsky.actor.defs#savedFeed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFeed {
    pub id: String,
    #[serde(rename = "type")]
    pub feed_type: String,
    pub value: String,
    pub pinned: bool,
}

/// 4. `app.bsky.actor.defs#savedFeedsPrefV2`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFeedsPrefV2 {
    pub items: Vec<SavedFeed>,
}

/// 5. `app.bsky.actor.defs#personalDetailsPref`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalDetailsPref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth_date: Option<Datetime>,
}

/// 6. `app.bsky.actor.defs#feedViewPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedViewPref {
    pub feed: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_replies: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_replies_by_unfollowed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_replies_by_like_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_reposts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_quote_posts: Option<bool>,
}

/// 7. `app.bsky.actor.defs#threadViewPref`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadViewPref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prioritize_followed_users: Option<bool>,
}

/// 8. `app.bsky.actor.defs#interestsPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterestsPref {
    pub tags: Vec<String>,
}

/// Single muted word entry (`app.bsky.actor.defs#mutedWord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutedWord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub value: String,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Datetime>,
}

/// 9. `app.bsky.actor.defs#mutedWordsPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutedWordsPref {
    pub items: Vec<MutedWord>,
}

/// 10. `app.bsky.actor.defs#hiddenPostsPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HiddenPostsPref {
    pub items: Vec<AtUri>,
}

/// Progress guide inside `BskyAppStatePref` (`app.bsky.actor.defs#bskyAppProgressGuide`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BskyAppProgressGuide {
    pub guide: String,
}

/// NUX state inside `BskyAppStatePref` (`app.bsky.actor.defs#nux`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Nux {
    pub id: String,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Datetime>,
}

/// 11. `app.bsky.actor.defs#bskyAppStatePref`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BskyAppStatePref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_progress_guide: Option<BskyAppProgressGuide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_nudges: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nuxs: Option<Vec<Nux>>,
}

/// Subscribed labeler reference (`app.bsky.actor.defs#labelerPrefItem`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelerPrefItem {
    pub did: Did,
}

/// 12. `app.bsky.actor.defs#labelersPref`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelersPref {
    pub labelers: Vec<LabelerPrefItem>,
}

/// 13. `app.bsky.actor.defs#postInteractionSettingsPref`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostInteractionSettingsPref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threadgate_allow_rules: Option<Vec<ThreadgateAllowRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgate_embedding_rules: Option<Vec<PostgateEmbeddingRule>>,
}

/// 14. `app.bsky.actor.defs#verificationPrefs`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_badges: Option<bool>,
}

/// 15. `app.bsky.actor.defs#declaredAgePref`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredAgePref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_over_age13: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_over_age16: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_over_age18: Option<bool>,
}

/// 16. `app.bsky.actor.defs#liveEventPreferences`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEventPreferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_feed_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_all_feeds: Option<bool>,
}

/// Complete `app.bsky.actor.defs#preferences` union covering all 16 canonical variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum Preferences {
    #[serde(rename = "app.bsky.actor.defs#adultContentPref")]
    AdultContentPref(AdultContentPref),
    #[serde(rename = "app.bsky.actor.defs#contentLabelPref")]
    ContentLabelPref(ContentLabelPref),
    #[serde(rename = "app.bsky.actor.defs#savedFeedsPref")]
    SavedFeedsPref(SavedFeedsPref),
    #[serde(rename = "app.bsky.actor.defs#savedFeedsPrefV2")]
    SavedFeedsPrefV2(SavedFeedsPrefV2),
    #[serde(rename = "app.bsky.actor.defs#personalDetailsPref")]
    PersonalDetailsPref(PersonalDetailsPref),
    #[serde(rename = "app.bsky.actor.defs#feedViewPref")]
    FeedViewPref(FeedViewPref),
    #[serde(rename = "app.bsky.actor.defs#threadViewPref")]
    ThreadViewPref(ThreadViewPref),
    #[serde(rename = "app.bsky.actor.defs#interestsPref")]
    InterestsPref(InterestsPref),
    #[serde(rename = "app.bsky.actor.defs#mutedWordsPref")]
    MutedWordsPref(MutedWordsPref),
    #[serde(rename = "app.bsky.actor.defs#hiddenPostsPref")]
    HiddenPostsPref(HiddenPostsPref),
    #[serde(rename = "app.bsky.actor.defs#bskyAppStatePref")]
    BskyAppStatePref(BskyAppStatePref),
    #[serde(rename = "app.bsky.actor.defs#labelersPref")]
    LabelersPref(LabelersPref),
    #[serde(rename = "app.bsky.actor.defs#postInteractionSettingsPref")]
    PostInteractionSettingsPref(PostInteractionSettingsPref),
    #[serde(rename = "app.bsky.actor.defs#verificationPrefs")]
    VerificationPrefs(VerificationPrefs),
    #[serde(rename = "app.bsky.actor.defs#declaredAgePref")]
    DeclaredAgePref(DeclaredAgePref),
    #[serde(rename = "app.bsky.actor.defs#liveEventPreferences")]
    LiveEventPreferences(LiveEventPreferences),
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.actor.defs#preferences";
        match self {
            Self::ContentLabelPref(p) => {
                if !matches!(p.visibility.as_str(), "ignore" | "show" | "warn" | "hide") {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        format!("invalid contentLabelPref visibility '{}'", p.visibility),
                    ));
                }
            }
            Self::SavedFeedsPrefV2(p) => {
                for item in &p.items {
                    if !matches!(item.feed_type.as_str(), "feed" | "list" | "timeline") {
                        return Err(AtprotoError::lexicon(
                            SCHEMA,
                            format!("invalid savedFeed type '{}'", item.feed_type),
                        ));
                    }
                }
            }
            Self::InterestsPref(p) => {
                if p.tags.len() > 100 {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        format!("interestsPref tags count {} exceeds max 100", p.tags.len()),
                    ));
                }
                for tag in &p.tags {
                    validate_text_limits(tag, TAG_MAX_BYTES, TAG_MAX_GRAPHEMES)
                        .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("interestsPref: {e}")))?;
                }
            }
            Self::MutedWordsPref(p) => {
                for word in &p.items {
                    validate_text_limits(&word.value, 10_000, 1_000)
                        .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("mutedWord: {e}")))?;
                    if word.targets.is_empty()
                        || !word
                            .targets
                            .iter()
                            .all(|t| matches!(t.as_str(), "content" | "tag"))
                    {
                        return Err(AtprotoError::lexicon(
                            SCHEMA,
                            "mutedWord targets must be non-empty and contain only 'content' or 'tag'",
                        ));
                    }
                    if let Some(at) = &word.actor_target
                        && !matches!(at.as_str(), "all" | "exclude-following")
                    {
                        return Err(AtprotoError::lexicon(
                            SCHEMA,
                            format!("invalid mutedWord actorTarget '{at}'"),
                        ));
                    }
                }
            }
            Self::LabelersPref(p) => {
                if p.labelers.len() > 20 {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        format!("labelersPref count {} exceeds max 20", p.labelers.len()),
                    ));
                }
            }
            Self::PostInteractionSettingsPref(p) => {
                if let Some(rules) = &p.threadgate_allow_rules
                    && rules.len() > 5
                {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        "threadgateAllowRules exceeds max 5",
                    ));
                }
                if let Some(rules) = &p.postgate_embedding_rules
                    && rules.len() > 5
                {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        "postgateEmbeddingRules exceeds max 5",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Validate for Preferences {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `app.bsky.actor.getPreferences`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPreferencesOutput {
    pub preferences: Vec<Preferences>,
}

/// Input of `app.bsky.actor.putPreferences`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutPreferencesInput {
    pub preferences: Vec<Preferences>,
}
