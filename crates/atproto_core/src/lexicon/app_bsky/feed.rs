//! `app.bsky.feed.*` post/repost/like/generator/gate records, hydrated views, and feedgen XRPC.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::actor::{ActorViewerState, ProfileView, ProfileViewBasic};
use crate::lexicon::app_bsky::embed::{EmbedView, RecordEmbed};
use crate::lexicon::app_bsky::graph::ListViewBasic;
use crate::lexicon::app_bsky::richtext::Facet;
use crate::lexicon::com_atproto::label::{Label, RecordLabels};
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::lexicon::{
    Validate, record_to_json_value, validate_blob, validate_opt_text, validate_req_text,
};
use crate::repo::BlobRef;
use crate::richtext::{
    TAG_MAX_BYTES, TAG_MAX_GRAPHEMES, validate_facets, validate_post_text, validate_text_limits,
};
use crate::syntax::{AtUri, Datetime, Did, Language};

/// Reply root & parent strong references (`app.bsky.feed.post#replyRef`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyRef {
    pub root: StrongRef,
    pub parent: StrongRef,
}

/// Bluesky post record (`app.bsky.feed.post`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostRecord {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facets: Option<Vec<Facet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<ReplyRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<RecordEmbed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub langs: Option<Vec<Language>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    pub created_at: Datetime,
}

impl PostRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.post";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = PostRecord::COLLECTION;
        validate_post_text(&self.text)
            .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("text: {e}")))?;
        if let Some(facets) = &self.facets {
            validate_facets(&self.text, facets)
                .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("facets: {e}")))?;
        }
        if let Some(embed) = &self.embed {
            embed.validate()?;
        }
        if let Some(langs) = &self.langs
            && langs.len() > 3
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("langs count {} exceeds max 3", langs.len()),
            ));
        }
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        if let Some(tags) = &self.tags {
            if tags.len() > 8 {
                return Err(AtprotoError::lexicon(
                    SCHEMA,
                    format!("tags count {} exceeds max 8", tags.len()),
                ));
            }
            for tag in tags {
                if tag.is_empty() {
                    return Err(AtprotoError::lexicon(SCHEMA, "tag must not be empty"));
                }
                validate_text_limits(tag, TAG_MAX_BYTES, TAG_MAX_GRAPHEMES)
                    .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("tags: {e}")))?;
            }
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for PostRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Repost record (`app.bsky.feed.repost`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepostRecord {
    pub subject: StrongRef,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<StrongRef>,
}

impl RepostRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.repost";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Like record (`app.bsky.feed.like`, rkey: `tid`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikeRecord {
    pub subject: StrongRef,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<StrongRef>,
}

impl LikeRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.like";

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

/// Custom feed generator publication record (`app.bsky.feed.generator`, rkey: `any`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratorRecord {
    pub did: Did,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_facets: Option<Vec<Facet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts_interactions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<RecordLabels>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_mode: Option<String>,
    pub created_at: Datetime,
}

impl GeneratorRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.generator";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = GeneratorRecord::COLLECTION;
        validate_req_text(SCHEMA, "displayName", &self.display_name, 240, 24)?;
        validate_opt_text(SCHEMA, "description", self.description.as_deref(), 3_000, 300)?;
        if let (Some(desc), Some(facets)) = (&self.description, &self.description_facets) {
            validate_facets(desc, facets)
                .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("descriptionFacets: {e}")))?;
        }
        if let Some(avatar) = &self.avatar {
            validate_blob(
                SCHEMA,
                "avatar",
                avatar,
                1_000_000,
                &["image/png", "image/jpeg"],
            )?;
        }
        if let Some(labels) = &self.labels {
            labels.validate()?;
        }
        if let Some(mode) = &self.content_mode
            && !matches!(
                mode.as_str(),
                "app.bsky.feed.defs#contentModeUnspecified"
                    | "app.bsky.feed.defs#contentModeVideo"
            )
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("unsupported contentMode '{mode}'"),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for GeneratorRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Reply-permission allow rule inside `app.bsky.feed.threadgate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ThreadgateAllowRule {
    #[serde(rename = "app.bsky.feed.threadgate#mentionRule")]
    MentionRule {},
    #[serde(rename = "app.bsky.feed.threadgate#followerRule")]
    FollowerRule {},
    #[serde(rename = "app.bsky.feed.threadgate#followingRule")]
    FollowingRule {},
    #[serde(rename = "app.bsky.feed.threadgate#listRule")]
    ListRule { list: AtUri },
}

/// Thread reply-gating record (`app.bsky.feed.threadgate`, rkey == target root post rkey).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadgateRecord {
    pub post: AtUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<ThreadgateAllowRule>>,
    pub created_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_replies: Option<Vec<AtUri>>,
}

impl ThreadgateRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.threadgate";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = ThreadgateRecord::COLLECTION;
        if let Some(allow) = &self.allow
            && allow.len() > 5
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("allow rules count {} exceeds max 5", allow.len()),
            ));
        }
        if let Some(hidden) = &self.hidden_replies
            && hidden.len() > 300
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("hiddenReplies count {} exceeds max 300", hidden.len()),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for ThreadgateRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Quote/embedding rule inside `app.bsky.feed.postgate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum PostgateEmbeddingRule {
    #[serde(rename = "app.bsky.feed.postgate#disableRule")]
    DisableRule {},
}

/// Post quote-detachment & embedding gate (`app.bsky.feed.postgate`, rkey == target post rkey).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgateRecord {
    pub created_at: Datetime,
    pub post: AtUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_embedding_uris: Option<Vec<AtUri>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_rules: Option<Vec<PostgateEmbeddingRule>>,
}

impl PostgateRecord {
    pub const COLLECTION: &'static str = "app.bsky.feed.postgate";

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = PostgateRecord::COLLECTION;
        if let Some(detached) = &self.detached_embedding_uris
            && detached.len() > 50
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "detachedEmbeddingUris count {} exceeds max 50",
                    detached.len()
                ),
            ));
        }
        if let Some(rules) = &self.embedding_rules
            && rules.len() > 5
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("embeddingRules count {} exceeds max 5", rules.len()),
            ));
        }
        Ok(())
    }

    pub fn to_record_json(&self) -> Result<serde_json::Value> {
        record_to_json_value(Self::COLLECTION, self)
    }
}

impl Validate for PostgateRecord {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Viewer-specific state on a hydrated post (`app.bsky.feed.defs#viewerState`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostViewerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repost: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmarked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// Hydrated threadgate view attached to a root post (`app.bsky.feed.defs#threadgateView`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadgateView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<AtUri>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists: Option<Vec<ListViewBasic>>,
}

/// Hydrated Bluesky post view (`app.bsky.feed.defs#postView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostView {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub author: ProfileViewBasic,
    pub record: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<EmbedView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repost_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_count: Option<u64>,
    pub indexed_at: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<PostViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threadgate: Option<ThreadgateView>,
}

/// Tombstone for a deleted/missing post (`app.bsky.feed.defs#notFoundPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotFoundPost {
    pub uri: AtUri,
    pub not_found: bool,
}

/// Minimal author block metadata (`app.bsky.feed.defs#blockedAuthor`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedAuthor {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ActorViewerState>,
}

/// Tombstone for a blocked post (`app.bsky.feed.defs#blockedPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPost {
    pub uri: AtUri,
    pub blocked: bool,
    pub author: BlockedAuthor,
}

/// Union for `reply.root` / `reply.parent` inside `FeedViewPost`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ReplyParentOrRoot {
    #[serde(rename = "app.bsky.feed.defs#postView")]
    PostView(Box<PostView>),
    #[serde(rename = "app.bsky.feed.defs#notFoundPost")]
    NotFoundPost(NotFoundPost),
    #[serde(rename = "app.bsky.feed.defs#blockedPost")]
    BlockedPost(BlockedPost),
}

/// Hydrated reply context (`app.bsky.feed.defs#replyRef`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyRefView {
    pub root: ReplyParentOrRoot,
    pub parent: ReplyParentOrRoot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grandparent_author: Option<ProfileViewBasic>,
}

/// Feed item attribution reason (`#reasonRepost` or `#reasonPin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum FeedReason {
    #[serde(rename = "app.bsky.feed.defs#reasonRepost", rename_all = "camelCase")]
    ReasonRepost {
        by: ProfileViewBasic,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<AtUri>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "crate::cid::opt_cid_as_string"
        )]
        cid: Option<CidV1>,
        indexed_at: Datetime,
    },
    #[serde(rename = "app.bsky.feed.defs#reasonPin")]
    ReasonPin {},
}

/// Timeline / feed item (`app.bsky.feed.defs#feedViewPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedViewPost {
    pub post: PostView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<ReplyRefView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<FeedReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<String>,
}

/// Extra thread metadata (`app.bsky.feed.defs#threadContext`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_author_like: Option<AtUri>,
}

/// Hydrated post thread node (`app.bsky.feed.defs#threadViewPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadViewPost {
    pub post: PostView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Box<ThreadViewNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<Vec<ThreadViewNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_context: Option<ThreadContext>,
}

/// Recursive thread node union (`#threadViewPost` | `#notFoundPost` | `#blockedPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ThreadViewNode {
    #[serde(rename = "app.bsky.feed.defs#threadViewPost")]
    ThreadViewPost(Box<ThreadViewPost>),
    #[serde(rename = "app.bsky.feed.defs#notFoundPost")]
    NotFoundPost(NotFoundPost),
    #[serde(rename = "app.bsky.feed.defs#blockedPost")]
    BlockedPost(BlockedPost),
}

/// Viewer state on a custom feed generator (`app.bsky.feed.defs#generatorViewerState`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratorViewerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<AtUri>,
}

/// Hydrated custom feed generator view (`app.bsky.feed.defs#generatorView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratorView {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub did: Did,
    pub creator: ProfileView,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_facets: Option<Vec<Facet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts_interactions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<GeneratorViewerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_mode: Option<String>,
    pub indexed_at: Datetime,
}

/// Reason inside `app.bsky.feed.defs#skeletonFeedPost`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum SkeletonReason {
    #[serde(rename = "app.bsky.feed.defs#skeletonReasonRepost")]
    Repost { repost: AtUri },
    #[serde(rename = "app.bsky.feed.defs#skeletonReasonPin")]
    Pin {},
}

/// Lightweight post reference emitted by custom feed generators (`app.bsky.feed.defs#skeletonFeedPost`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkeletonFeedPost {
    pub post: AtUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SkeletonReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_context: Option<String>,
}

/// Feed interaction telemetry event (`app.bsky.feed.defs#interaction`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Interaction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<AtUri>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<String>,
}

/// Published feed entry in `app.bsky.feed.describeFeedGenerator`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeFeedGeneratorFeed {
    pub uri: AtUri,
}

/// Optional legal links in `app.bsky.feed.describeFeedGenerator`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeFeedGeneratorLinks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms_of_service: Option<String>,
}

/// Output of `app.bsky.feed.describeFeedGenerator`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeFeedGeneratorOutput {
    pub did: Did,
    pub feeds: Vec<DescribeFeedGeneratorFeed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<DescribeFeedGeneratorLinks>,
}

/// Output of `app.bsky.feed.getFeedSkeleton`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFeedSkeletonOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub feed: Vec<SkeletonFeedPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<String>,
}

/// Input of `app.bsky.feed.sendInteractions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendInteractionsInput {
    pub interactions: Vec<Interaction>,
}
