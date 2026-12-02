//! Complete view hydration engine (`PostView`, `FeedViewPost`, `ThreadViewPost`, `ProfileView*`,
//! `GeneratorView`, `ListView*`, `StarterPackView*`, `LabelerView*`, `Notification`, `BookmarkView`).

use std::str::FromStr;

use chrono::{Duration as ChronoDuration, Utc};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{
    ActorViewerState, KnownFollowers, ProfileAssociated, ProfileAssociatedActivitySubscription,
    ProfileAssociatedChat, ProfileView, ProfileViewBasic, ProfileViewDetailed, StatusRecord,
    StatusView, VerificationState, VerificationView,
};
use atproto_core::lexicon::app_bsky::bookmark::{BookmarkItem, BookmarkView};
use atproto_core::lexicon::app_bsky::embed::{
    EmbedExternalView, EmbedExternalViewObject, EmbedGalleryView, EmbedImageView, EmbedImagesView,
    EmbedMedia, EmbedMediaView, EmbedRecordView, EmbedRecordViewUnion, EmbedRecordWithMediaView,
    EmbedVideoView, EmbedView, RecordEmbed, ViewBlocked, ViewDetached, ViewNotFound, ViewRecord,
};
use atproto_core::lexicon::app_bsky::feed::{
    BlockedAuthor, BlockedPost, FeedReason, FeedViewPost, GeneratorView, GeneratorViewerState,
    NotFoundPost, PostRecord, PostView, PostViewerState, ReplyParentOrRoot, ReplyRefView,
    ThreadContext, ThreadViewNode, ThreadViewPost, ThreadgateRecord, ThreadgateView,
};
use atproto_core::lexicon::app_bsky::graph::{
    ListItemView, ListPurpose, ListView, ListViewBasic, ListViewerState, StarterPackFeedItem,
    StarterPackView, StarterPackViewBasic,
};
use atproto_core::lexicon::app_bsky::labeler::{
    LabelerPolicies, LabelerView, LabelerViewDetailed, LabelerViewerState,
};
use atproto_core::lexicon::app_bsky::notification::{Notification, NotificationReason};
use atproto_core::lexicon::app_bsky::richtext::Facet;
use atproto_core::lexicon::com_atproto::moderation::ModerationReasonType;
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::syntax::{AtUri, Datetime, Did, Handle, Nsid};

use crate::error::AppViewResult;
use crate::media_proxy::{ImagePreset, build_image_url};
use crate::safety::{
    LabelContext, can_reply_under_threadgate, is_embedding_disabled_by_postgate,
    is_quote_detached_by_postgate, is_reply_hidden_by_threadgate, resolve_block_status,
    resolve_mute_status,
};
use crate::store::{
    ActorRow, AppViewStore, BookmarkRow, FeedGenRow, FeedItemCandidate, LabelerServiceRow,
    ListRow, NotificationRow, PostRow, StarterPackRow, ThreadgateRow,
};
use crate::types::{GetPostThreadOutput, LabelerServiceViewUnion};

/// Per-request hydration context binding store, service URL, viewer DID, active labels, and trusted verifiers.
pub struct HydrationCtx<'a> {
    pub store: &'a AppViewStore,
    pub service_url: &'a str,
    pub viewer: Option<&'a Did>,
    pub labels: &'a LabelContext,
    pub trusted_verifiers: std::collections::HashSet<Did>,
}

impl<'a> HydrationCtx<'a> {
    /// Hydrates a `ProfileViewBasic` for `did`, creating a minimal fallback if only DID is known.
    pub fn hydrate_profile_basic(&self, did_str: &str) -> AppViewResult<Option<ProfileViewBasic>> {
        let Some(actor) = self.store.get_actor(did_str)? else {
            return Ok(None);
        };
        self.actor_to_profile_basic(&actor).map(Some)
    }

    /// Hydrates a `ProfileView` for `did`.
    pub fn hydrate_profile(&self, did_str: &str) -> AppViewResult<Option<ProfileView>> {
        let Some(actor) = self.store.get_actor(did_str)? else {
            return Ok(None);
        };
        self.actor_to_profile_view(&actor).map(Some)
    }

    /// Hydrates a `ProfileViewDetailed` for `did`.
    pub fn hydrate_profile_detailed(
        &self,
        did_str: &str,
    ) -> AppViewResult<Option<ProfileViewDetailed>> {
        let Some(actor) = self.store.get_actor(did_str)? else {
            return Ok(None);
        };
        self.actor_to_profile_detailed(&actor).map(Some)
    }

    pub fn actor_to_profile_basic(&self, actor: &ActorRow) -> AppViewResult<ProfileViewBasic> {
        let did = Did::parse(&actor.did)?;
        let handle = Handle::parse(&actor.handle).unwrap_or_else(|_| Handle::invalid());
        let avatar = self.opt_image_url(ImagePreset::Avatar, &did, actor.avatar_cid.as_deref());
        let created_at = actor
            .profile_created_at
            .as_deref()
            .and_then(|s| Datetime::parse(s).ok());
        let indexed_at = Datetime::parse(&actor.indexed_at).unwrap_or_else(|_| Datetime::now());
        let labels = self.labels.labels_for_subject(
            did.as_str(),
            actor.self_labels_json.as_deref(),
            &did,
            None,
            created_at.clone().unwrap_or(indexed_at),
        );
        let viewer = self.hydrate_actor_viewer(&did, false)?;
        let associated = build_profile_associated(actor);
        let verification = self.hydrate_verification(&actor.did, &actor.handle, actor.display_name.as_deref())?;
        let status = self.hydrate_actor_status(&did)?;

        Ok(ProfileViewBasic {
            did,
            handle,
            display_name: actor.display_name.clone(),
            pronouns: actor.pronouns.clone(),
            avatar,
            associated,
            viewer,
            labels: Some(labels),
            created_at,
            verification,
            status,
        })
    }

    pub fn actor_to_profile_view(&self, actor: &ActorRow) -> AppViewResult<ProfileView> {
        let basic = self.actor_to_profile_basic(actor)?;
        let indexed_at = actor
            .profile_indexed_at
            .as_deref()
            .or(Some(actor.indexed_at.as_str()))
            .and_then(|s| Datetime::parse(s).ok());
        Ok(ProfileView {
            did: basic.did,
            handle: basic.handle,
            display_name: basic.display_name,
            pronouns: basic.pronouns,
            description: actor.description.clone(),
            avatar: basic.avatar,
            associated: basic.associated,
            indexed_at,
            created_at: basic.created_at,
            viewer: basic.viewer,
            labels: basic.labels,
            verification: basic.verification,
            status: basic.status,
        })
    }

    pub fn actor_to_profile_detailed(&self, actor: &ActorRow) -> AppViewResult<ProfileViewDetailed> {
        let did = Did::parse(&actor.did)?;
        let handle = Handle::parse(&actor.handle).unwrap_or_else(|_| Handle::invalid());
        let avatar = self.opt_image_url(ImagePreset::Avatar, &did, actor.avatar_cid.as_deref());
        let banner = self.opt_image_url(ImagePreset::Banner, &did, actor.banner_cid.as_deref());
        let created_at = actor
            .profile_created_at
            .as_deref()
            .and_then(|s| Datetime::parse(s).ok());
        let indexed_at = actor
            .profile_indexed_at
            .as_deref()
            .or(Some(actor.indexed_at.as_str()))
            .and_then(|s| Datetime::parse(s).ok());
        let labels = self.labels.labels_for_subject(
            did.as_str(),
            actor.self_labels_json.as_deref(),
            &did,
            None,
            created_at
                .clone()
                .or_else(|| indexed_at.clone())
                .unwrap_or_else(Datetime::now),
        );
        let viewer = self.hydrate_actor_viewer(&did, true)?;
        let pinned_post = match (&actor.pinned_post_uri, &actor.pinned_post_cid) {
            (Some(u), Some(c)) => match (AtUri::parse(u), CidV1::from_str(c)) {
                (Ok(uri), Ok(cid)) => Some(StrongRef { uri, cid }),
                _ => None,
            },
            _ => None,
        };
        let joined_via_starter_pack = match &actor.joined_via_starter_pack_uri {
            Some(sp_uri) => self
                .store
                .get_starter_pack(sp_uri)?
                .map(|sp| self.hydrate_starter_pack_basic(&sp))
                .transpose()?
                .map(Box::new),
            None => None,
        };

        Ok(ProfileViewDetailed {
            did: did.clone(),
            handle,
            display_name: actor.display_name.clone(),
            pronouns: actor.pronouns.clone(),
            description: actor.description.clone(),
            website: actor.website.clone(),
            avatar,
            banner,
            followers_count: Some(actor.followers_count.max(0) as u64),
            follows_count: Some(actor.follows_count.max(0) as u64),
            posts_count: Some(actor.posts_count.max(0) as u64),
            associated: build_profile_associated(actor),
            joined_via_starter_pack,
            indexed_at,
            created_at,
            viewer,
            labels: Some(labels),
            pinned_post,
            verification: self.hydrate_verification(&actor.did, &actor.handle, actor.display_name.as_deref())?,
            status: self.hydrate_actor_status(&did)?,
        })
    }

    pub fn hydrate_actor_viewer(
        &self,
        target: &Did,
        include_known_followers: bool,
    ) -> AppViewResult<Option<ActorViewerState>> {
        let Some(viewer) = self.viewer else {
            return Ok(None);
        };
        let block = resolve_block_status(self.store, viewer, target.as_str())?;
        let mute = resolve_mute_status(self.store, viewer, target)?;
        let following = self
            .store
            .find_follow_uri(viewer.as_str(), target.as_str())?
            .and_then(|u| AtUri::parse(&u).ok());
        let followed_by = self
            .store
            .find_follow_uri(target.as_str(), viewer.as_str())?
            .and_then(|u| AtUri::parse(&u).ok());

        let muted_by_list = match &mute.muted_by_list_uri {
            Some(lu) => self
                .store
                .get_list(lu)?
                .map(|row| self.hydrate_list_basic(&row))
                .transpose()?
                .map(Box::new),
            None => None,
        };
        let blocking_by_list = match &block.blocking_by_list_uri {
            Some(lu) => self
                .store
                .get_list(lu)?
                .map(|row| self.hydrate_list_basic(&row))
                .transpose()?
                .map(Box::new),
            None => None,
        };

        let known_followers = if include_known_followers && viewer != target {
            let (dids, count, _) =
                self.store
                    .get_known_followers(viewer.as_str(), target.as_str(), 5, None)?;
            if count > 0 {
                let mut profiles = Vec::new();
                for d in dids {
                    if let Some(p) = self.hydrate_profile_basic(&d)? {
                        profiles.push(p);
                    }
                }
                Some(KnownFollowers {
                    count,
                    followers: profiles,
                })
            } else {
                None
            }
        } else {
            None
        };

        Ok(Some(ActorViewerState {
            muted: Some(mute.is_muted_any()),
            muted_by_list,
            blocked_by: Some(block.blocked_by),
            blocking: block.blocking,
            blocking_by_list,
            following,
            followed_by,
            known_followers,
        }))
    }

    pub fn hydrate_list_basic(&self, row: &ListRow) -> AppViewResult<ListViewBasic> {
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let creator_did = Did::parse(&row.creator_did)?;
        let purpose = parse_list_purpose(&row.purpose);
        let avatar = self.opt_image_url(ImagePreset::Avatar, &creator_did, row.avatar_cid.as_deref());
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let labels = self.labels.labels_for_subject(
            &row.uri,
            row.self_labels_json.as_deref(),
            &creator_did,
            Some(cid.clone()),
            indexed_at.clone(),
        );
        let viewer = self.hydrate_list_viewer(&row.uri)?;

        Ok(ListViewBasic {
            uri,
            cid,
            name: row.name.clone(),
            purpose,
            avatar,
            list_item_count: Some(row.list_item_count.max(0) as u64),
            labels: Some(labels),
            viewer,
            indexed_at: Some(indexed_at),
        })
    }

    pub fn hydrate_list(&self, row: &ListRow) -> AppViewResult<ListView> {
        let basic = self.hydrate_list_basic(row)?;
        let creator = self.hydrate_profile_or_stub(&row.creator_did)?;
        let description_facets: Option<Vec<Facet>> = row
            .description_facets_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok());
        Ok(ListView {
            uri: basic.uri,
            cid: basic.cid,
            creator,
            name: basic.name,
            purpose: basic.purpose,
            description: row.description.clone(),
            description_facets,
            avatar: basic.avatar,
            list_item_count: basic.list_item_count,
            labels: basic.labels,
            viewer: basic.viewer,
            indexed_at: basic.indexed_at.unwrap_or_else(Datetime::now),
        })
    }

    pub fn hydrate_generator(&self, row: &FeedGenRow) -> AppViewResult<GeneratorView> {
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let service_did = Did::parse(&row.service_did)?;
        let creator_did = Did::parse(&row.creator_did)?;
        let creator = self.hydrate_profile_or_stub(&row.creator_did)?;
        let avatar = self.opt_image_url(ImagePreset::Avatar, &creator_did, row.avatar_cid.as_deref());
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let description_facets: Option<Vec<Facet>> = row
            .description_facets_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok());
        let labels = self.labels.labels_for_subject(
            &row.uri,
            row.self_labels_json.as_deref(),
            &creator_did,
            Some(cid.clone()),
            indexed_at.clone(),
        );
        let viewer = match self.viewer {
            Some(v) => Some(GeneratorViewerState {
                like: self
                    .store
                    .find_like_uri(v.as_str(), &row.uri)?
                    .and_then(|u| AtUri::parse(&u).ok()),
            }),
            None => None,
        };

        Ok(GeneratorView {
            uri,
            cid,
            did: service_did,
            creator,
            display_name: row.display_name.clone(),
            description: row.description.clone(),
            description_facets,
            avatar,
            like_count: Some(row.like_count.max(0) as u64),
            accepts_interactions: Some(row.accepts_interactions),
            labels: Some(labels),
            viewer,
            content_mode: row.content_mode.clone(),
            indexed_at,
        })
    }

    pub fn hydrate_starter_pack_basic(
        &self,
        row: &StarterPackRow,
    ) -> AppViewResult<StarterPackViewBasic> {
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let creator = self.hydrate_profile_basic_or_stub(&row.creator_did)?;
        let record: serde_json::Value = serde_json::from_str(&row.record_json)?;
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let list_item_count = self
            .store
            .get_list(&row.list_uri)?
            .map(|l| l.list_item_count.max(0) as u64);
        let creator_did = Did::parse(&row.creator_did)?;
        let labels = self.labels.labels_for_subject(
            &row.uri,
            None,
            &creator_did,
            Some(cid.clone()),
            indexed_at.clone(),
        );

        Ok(StarterPackViewBasic {
            uri,
            cid,
            record,
            creator,
            list_item_count,
            joined_week_count: Some(row.joined_all_time_count.max(0) as u64),
            joined_all_time_count: Some(row.joined_all_time_count.max(0) as u64),
            labels: Some(labels),
            indexed_at,
        })
    }

    pub fn hydrate_starter_pack(&self, row: &StarterPackRow) -> AppViewResult<StarterPackView> {
        let basic = self.hydrate_starter_pack_basic(row)?;
        let list = match self.store.get_list(&row.list_uri)? {
            Some(l) => Some(self.hydrate_list_basic(&l)?),
            None => None,
        };
        let (raw_items, _) = self.store.get_list_items(&row.list_uri, 12, None)?;
        let mut list_items_sample = Vec::with_capacity(raw_items.len());
        for item in raw_items {
            if let Ok(item_uri) = AtUri::parse(&item.uri) {
                let subject = self.hydrate_profile_or_stub(&item.subject_did)?;
                list_items_sample.push(ListItemView {
                    uri: item_uri,
                    subject,
                });
            }
        }
        let mut feeds = Vec::new();
        if let Some(fj) = &row.feeds_json
            && let Ok(items) = serde_json::from_str::<Vec<StarterPackFeedItem>>(fj)
        {
            for fi in items {
                if let Some(fg) = self.store.get_feed_generator(fi.uri.as_str())? {
                    feeds.push(self.hydrate_generator(&fg)?);
                }
            }
        }
        Ok(StarterPackView {
            uri: basic.uri,
            cid: basic.cid,
            record: basic.record,
            creator: basic.creator,
            list,
            list_items_sample: Some(list_items_sample),
            feeds: Some(feeds),
            joined_week_count: basic.joined_week_count,
            joined_all_time_count: basic.joined_all_time_count,
            labels: basic.labels,
            indexed_at: basic.indexed_at,
        })
    }

    pub fn hydrate_labeler_service(
        &self,
        row: &LabelerServiceRow,
        detailed: bool,
    ) -> AppViewResult<LabelerServiceViewUnion> {
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let creator_did = Did::parse(&row.did)?;
        let creator = self.hydrate_profile_or_stub(&row.did)?;
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let labels = self.labels.labels_for_subject(
            &row.uri,
            row.self_labels_json.as_deref(),
            &creator_did,
            Some(cid.clone()),
            indexed_at.clone(),
        );
        let viewer = match self.viewer {
            Some(v) => Some(LabelerViewerState {
                like: self
                    .store
                    .find_like_uri(v.as_str(), &row.uri)?
                    .and_then(|u| AtUri::parse(&u).ok()),
            }),
            None => None,
        };
        if detailed {
            let policies: LabelerPolicies = serde_json::from_str(&row.policies_json)?;
            let reason_types: Option<Vec<ModerationReasonType>> = row
                .reason_types_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok());
            let subject_types: Option<Vec<String>> = row
                .subject_types_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok());
            let subject_collections: Option<Vec<Nsid>> = row
                .subject_collections_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok());
            Ok(LabelerServiceViewUnion::LabelerViewDetailed(Box::new(
                LabelerViewDetailed {
                    uri,
                    cid,
                    creator,
                    policies,
                    like_count: Some(row.like_count.max(0) as u64),
                    viewer,
                    indexed_at,
                    labels: Some(labels),
                    reason_types,
                    subject_types,
                    subject_collections,
                },
            )))
        } else {
            Ok(LabelerServiceViewUnion::LabelerView(Box::new(LabelerView {
                uri,
                cid,
                creator,
                like_count: Some(row.like_count.max(0) as u64),
                viewer,
                indexed_at,
                labels: Some(labels),
            })))
        }
    }

    /// Hydrates a `PostView`, returning `Ok(None)` if the post or its author is redacted by a
    /// `;redact` labeler (`!takedown`/`!suspend`).
    pub fn hydrate_post(&self, row: &PostRow, embed_depth: u8) -> AppViewResult<Option<PostView>> {
        if self.labels.is_redacted(&row.uri) || self.labels.is_redacted(&row.author_did) {
            return Ok(None);
        }
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let author_did = Did::parse(&row.author_did)?;
        let author = self.hydrate_profile_basic_or_stub(&row.author_did)?;
        let record: serde_json::Value = serde_json::from_str(&row.record_json)?;
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let created_at = Datetime::parse(&row.created_at).unwrap_or_else(|_| indexed_at.clone());

        let embed = if let Ok(parsed_post) = serde_json::from_value::<PostRecord>(record.clone()) {
            match parsed_post.embed {
                Some(ref rec_embed) => {
                    self.hydrate_record_embed(&author_did, &row.uri, rec_embed, embed_depth)?
                }
                None => None,
            }
        } else {
            None
        };

        let root_uri = row.reply_root_uri.as_deref().unwrap_or(row.uri.as_str());
        let root_post_opt = if root_uri == row.uri {
            Some(row.clone())
        } else {
            self.store.get_post(root_uri)?
        };
        let threadgate_row = self.store.get_threadgate(root_uri)?;
        let postgate_row = self.store.get_postgate(&row.uri)?;

        let threadgate_view = if row.reply_root_uri.is_none() {
            threadgate_row
                .as_ref()
                .map(|tg| self.hydrate_threadgate_view(tg))
                .transpose()?
        } else {
            None
        };

        let viewer = self.hydrate_post_viewer(
            row,
            root_uri,
            root_post_opt.as_ref(),
            threadgate_row.as_ref(),
            postgate_row.as_ref(),
        )?;

        let labels = self.labels.labels_for_subject(
            &row.uri,
            row.self_labels_json.as_deref(),
            &author_did,
            Some(cid.clone()),
            created_at,
        );

        Ok(Some(PostView {
            uri,
            cid,
            author,
            record,
            embed,
            bookmark_count: Some(row.bookmark_count.max(0) as u64),
            reply_count: Some(row.reply_count.max(0) as u64),
            repost_count: Some(row.repost_count.max(0) as u64),
            like_count: Some(row.like_count.max(0) as u64),
            quote_count: Some(row.quote_count.max(0) as u64),
            indexed_at,
            viewer,
            labels: Some(labels),
            threadgate: threadgate_view,
        }))
    }

    /// Hydrates a `FeedViewPost`, applying bi-directional blocks, unilateral mutes
    /// (`onlyReposts`/`onlyQuoteposts`), and `;redact` label takedowns.
    pub fn hydrate_feed_view_post(
        &self,
        cand: &FeedItemCandidate,
        apply_mutes: bool,
    ) -> AppViewResult<Option<FeedViewPost>> {
        let Some(post_row) = self.store.get_post(&cand.post_uri)? else {
            return Ok(None);
        };
        if self.labels.is_redacted(&post_row.uri) || self.labels.is_redacted(&post_row.author_did) {
            return Ok(None);
        }

        if let Some(viewer) = self.viewer {
            if resolve_block_status(self.store, viewer, &post_row.author_did)?.is_blocked() {
                return Ok(None);
            }
            if let Some(ref reposter) = cand.repost_by_did
                && resolve_block_status(self.store, viewer, reposter)?.is_blocked()
            {
                return Ok(None);
            }
            if apply_mutes {
                if let Ok(author_did) = Did::parse(&post_row.author_did) {
                    let mute = resolve_mute_status(self.store, viewer, &author_did)?;
                    if mute.is_muted_any() {
                        return Ok(None);
                    }
                    if mute.only_quoteposts && post_row.quote_uri.is_some() {
                        return Ok(None);
                    }
                }
                if let Some(ref reposter) = cand.repost_by_did
                    && let Ok(reposter_did) = Did::parse(reposter)
                {
                    let rmute = resolve_mute_status(self.store, viewer, &reposter_did)?;
                    if rmute.is_muted_any() || rmute.only_reposts {
                        return Ok(None);
                    }
                }
            }
        }

        let Some(post_view) = self.hydrate_post(&post_row, 0)? else {
            return Ok(None);
        };

        let reply = match (&post_row.reply_root_uri, &post_row.reply_parent_uri) {
            (Some(root_u), Some(parent_u)) => {
                let root_node = self.hydrate_reply_parent_or_root(root_u)?;
                let parent_node = self.hydrate_reply_parent_or_root(parent_u)?;
                let grandparent_author = self
                    .store
                    .get_post(parent_u)?
                    .and_then(|p| p.reply_parent_uri)
                    .and_then(|gp_u| self.store.get_post(&gp_u).ok().flatten())
                    .and_then(|gp| self.hydrate_profile_basic(&gp.author_did).ok().flatten());
                Some(ReplyRefView {
                    root: root_node,
                    parent: parent_node,
                    grandparent_author,
                })
            }
            _ => None,
        };

        let reason = if cand.is_pin {
            Some(FeedReason::ReasonPin {})
        } else if let (Some(by_did), Some(idx_iso)) =
            (&cand.repost_by_did, &cand.repost_indexed_at)
        {
            let by = self.hydrate_profile_basic_or_stub(by_did)?;
            let indexed_at = Datetime::parse(idx_iso).unwrap_or_else(|_| Datetime::now());
            Some(FeedReason::ReasonRepost {
                by,
                uri: cand.repost_uri.as_deref().and_then(|u| AtUri::parse(u).ok()),
                cid: cand.repost_cid.as_deref().and_then(|c| CidV1::from_str(c).ok()),
                indexed_at,
            })
        } else {
            None
        };

        Ok(Some(FeedViewPost {
            post: post_view,
            reply,
            reason,
            feed_context: None,
            req_id: None,
        }))
    }

    /// Hydrates a complete `getPostThread` tree enforcing Threadgate (`allow` + `hiddenReplies`),
    /// direct/`#modlist` blocks (`#blockedPost`), and `;redact` takedowns (`#notFoundPost`).
    pub fn hydrate_thread(
        &self,
        anchor_uri: &AtUri,
        depth: usize,
        parent_height: usize,
    ) -> AppViewResult<GetPostThreadOutput> {
        let Some(anchor_row) = self.store.get_post(anchor_uri.as_str())? else {
            return Ok(GetPostThreadOutput {
                thread: ThreadViewNode::NotFoundPost(NotFoundPost {
                    uri: anchor_uri.clone(),
                    not_found: true,
                }),
                threadgate: None,
            });
        };

        if self.labels.is_redacted(&anchor_row.uri)
            || self.labels.is_redacted(&anchor_row.author_did)
        {
            return Ok(GetPostThreadOutput {
                thread: ThreadViewNode::NotFoundPost(NotFoundPost {
                    uri: anchor_uri.clone(),
                    not_found: true,
                }),
                threadgate: None,
            });
        }

        if let Some(blocked_node) = self.check_thread_blocked(&anchor_row)? {
            return Ok(GetPostThreadOutput {
                thread: blocked_node,
                threadgate: None,
            });
        }

        let root_uri = anchor_row
            .reply_root_uri
            .as_deref()
            .unwrap_or(anchor_row.uri.as_str());
        let root_post = if root_uri == anchor_row.uri {
            Some(anchor_row.clone())
        } else {
            self.store.get_post(root_uri)?
        };
        let threadgate_row = self.store.get_threadgate(root_uri)?;
        let threadgate_view = threadgate_row
            .as_ref()
            .map(|tg| self.hydrate_threadgate_view(tg))
            .transpose()?;

        let Some(anchor_view) = self.hydrate_post(&anchor_row, 0)? else {
            return Ok(GetPostThreadOutput {
                thread: ThreadViewNode::NotFoundPost(NotFoundPost {
                    uri: anchor_uri.clone(),
                    not_found: true,
                }),
                threadgate: threadgate_view,
            });
        };

        let parent = if parent_height > 0 {
            match &anchor_row.reply_parent_uri {
                Some(p_uri) => Some(Box::new(self.hydrate_parent_chain(p_uri, parent_height)?)),
                None => None,
            }
        } else {
            None
        };

        let replies = if depth > 0 {
            Some(self.hydrate_reply_children(
                &anchor_row.uri,
                depth,
                root_post.as_ref(),
                threadgate_row.as_ref(),
            )?)
        } else {
            None
        };

        let thread_context = self.build_thread_context(&anchor_row, root_post.as_ref())?;

        Ok(GetPostThreadOutput {
            thread: ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
                post: anchor_view,
                parent,
                replies,
                thread_context,
            })),
            threadgate: threadgate_view,
        })
    }

    /// Hydrates a `BookmarkView`, rendering deleted/redacted posts as `#notFoundPost` and
    /// blocked authors as `#blockedPost`.
    pub fn hydrate_bookmark(&self, row: &BookmarkRow) -> AppViewResult<BookmarkView> {
        let uri = AtUri::parse(&row.post_uri)?;
        let cid = CidV1::from_str(&row.post_cid)?;
        let created_at = Datetime::parse(&row.created_at).ok();

        let item = match self.store.get_post(&row.post_uri)? {
            None => BookmarkItem::NotFoundPost(NotFoundPost {
                uri: uri.clone(),
                not_found: true,
            }),
            Some(post_row) => {
                if self.labels.is_redacted(&post_row.uri)
                    || self.labels.is_redacted(&post_row.author_did)
                {
                    BookmarkItem::NotFoundPost(NotFoundPost {
                        uri: uri.clone(),
                        not_found: true,
                    })
                } else if let Some(viewer) = self.viewer
                    && resolve_block_status(self.store, viewer, &post_row.author_did)?.is_blocked()
                {
                    let author_did = Did::parse(&post_row.author_did)?;
                    let author_viewer = self.hydrate_actor_viewer(&author_did, false)?;
                    BookmarkItem::BlockedPost(BlockedPost {
                        uri: uri.clone(),
                        blocked: true,
                        author: BlockedAuthor {
                            did: author_did,
                            viewer: author_viewer,
                        },
                    })
                } else {
                    match self.hydrate_post(&post_row, 0)? {
                        Some(pv) => BookmarkItem::PostView(Box::new(pv)),
                        None => BookmarkItem::NotFoundPost(NotFoundPost {
                            uri: uri.clone(),
                            not_found: true,
                        }),
                    }
                }
            }
        };

        Ok(BookmarkView {
            subject: StrongRef { uri, cid },
            created_at,
            item,
        })
    }

    /// Hydrates a single notification row, suppressing redacted, blocked/muted authors, and muted threads.
    pub fn hydrate_notification(
        &self,
        row: &NotificationRow,
        seen_ms: i64,
    ) -> AppViewResult<Option<Notification>> {
        if self.labels.is_redacted(&row.uri)
            || self.labels.is_redacted(&row.author_did)
            || row
                .reason_subject
                .as_deref()
                .is_some_and(|s| self.labels.is_redacted(s))
        {
            return Ok(None);
        }
        if let Some(viewer) = self.viewer {
            if resolve_block_status(self.store, viewer, &row.author_did)?.is_blocked() {
                return Ok(None);
            }
            if let Ok(author_did) = Did::parse(&row.author_did)
                && resolve_mute_status(self.store, viewer, &author_did)?.is_muted_any()
            {
                return Ok(None);
            }
            if let Some(ref subj) = row.reason_subject {
                let root = self
                    .store
                    .get_post(subj)?
                    .and_then(|p| p.reply_root_uri)
                    .unwrap_or_else(|| subj.clone());
                if self.store.is_thread_muted(viewer, &root)? {
                    return Ok(None);
                }
            }
        }
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let author = self.hydrate_profile_or_stub(&row.author_did)?;
        let reason_subject = row
            .reason_subject
            .as_deref()
            .and_then(|s| AtUri::parse(s).ok());
        let record: serde_json::Value =
            serde_json::from_str(&row.record_json).unwrap_or_else(|_| serde_json::json!({}));
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        let author_did = Did::parse(&row.author_did)?;
        let labels = self.labels.labels_for_subject(
            &row.uri,
            None,
            &author_did,
            Some(cid.clone()),
            indexed_at.clone(),
        );
        Ok(Some(Notification {
            uri,
            cid,
            author,
            reason: NotificationReason::from_reason(&row.reason),
            reason_subject,
            record,
            is_read: row.indexed_at_ms <= seen_ms,
            indexed_at,
            labels: Some(labels),
        }))
    }

    // -----------------------------------------------------------------------
    // Private helpers
    // -----------------------------------------------------------------------

    fn hydrate_parent_chain(&self, uri_str: &str, remaining: usize) -> AppViewResult<ThreadViewNode> {
        let uri = AtUri::parse(uri_str)?;
        let Some(row) = self.store.get_post(uri_str)? else {
            return Ok(ThreadViewNode::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            }));
        };
        if self.labels.is_redacted(&row.uri) || self.labels.is_redacted(&row.author_did) {
            return Ok(ThreadViewNode::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            }));
        }
        if let Some(blocked) = self.check_thread_blocked(&row)? {
            return Ok(blocked);
        }
        let Some(post_view) = self.hydrate_post(&row, 0)? else {
            return Ok(ThreadViewNode::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            }));
        };
        let parent = if remaining > 1 {
            match &row.reply_parent_uri {
                Some(gp) => Some(Box::new(self.hydrate_parent_chain(gp, remaining - 1)?)),
                None => None,
            }
        } else {
            None
        };
        Ok(ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
            post: post_view,
            parent,
            replies: None,
            thread_context: None,
        })))
    }

    fn hydrate_reply_children(
        &self,
        parent_uri: &str,
        remaining_depth: usize,
        root_post: Option<&PostRow>,
        threadgate: Option<&ThreadgateRow>,
    ) -> AppViewResult<Vec<ThreadViewNode>> {
        let children = self.store.get_direct_replies(parent_uri)?;
        let mut out = Vec::new();
        for child in children {
            if let Some(tg) = threadgate {
                if is_reply_hidden_by_threadgate(tg, &child.uri) {
                    continue;
                }
                if let Some(root) = root_post
                    && !can_reply_under_threadgate(self.store, tg, root, &child.author_did)?
                {
                    continue;
                }
            }
            if self.labels.is_redacted(&child.uri) || self.labels.is_redacted(&child.author_did) {
                continue;
            }
            if let Some(blocked) = self.check_thread_blocked(&child)? {
                out.push(blocked);
                continue;
            }
            let Some(post_view) = self.hydrate_post(&child, 0)? else {
                continue;
            };
            let nested = if remaining_depth > 1 {
                Some(self.hydrate_reply_children(
                    &child.uri,
                    remaining_depth - 1,
                    root_post,
                    threadgate,
                )?)
            } else {
                None
            };
            let thread_context = self.build_thread_context(&child, root_post)?;
            out.push(ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
                post: post_view,
                parent: None,
                replies: nested,
                thread_context,
            })));
        }
        Ok(out)
    }

    fn check_thread_blocked(&self, row: &PostRow) -> AppViewResult<Option<ThreadViewNode>> {
        let Some(viewer) = self.viewer else {
            return Ok(None);
        };
        let block = resolve_block_status(self.store, viewer, &row.author_did)?;
        if !block.is_blocked() {
            return Ok(None);
        }
        let uri = AtUri::parse(&row.uri)?;
        let author_did = Did::parse(&row.author_did)?;
        let author_viewer = self.hydrate_actor_viewer(&author_did, false)?;
        Ok(Some(ThreadViewNode::BlockedPost(BlockedPost {
            uri,
            blocked: true,
            author: BlockedAuthor {
                did: author_did,
                viewer: author_viewer,
            },
        })))
    }

    fn build_thread_context(
        &self,
        post: &PostRow,
        root_post: Option<&PostRow>,
    ) -> AppViewResult<Option<ThreadContext>> {
        let Some(root) = root_post else {
            return Ok(None);
        };
        let root_like = self
            .store
            .find_like_uri(&root.author_did, &post.uri)?
            .and_then(|u| AtUri::parse(&u).ok());
        Ok(root_like.map(|u| ThreadContext {
            root_author_like: Some(u),
        }))
    }

    fn hydrate_reply_parent_or_root(&self, uri_str: &str) -> AppViewResult<ReplyParentOrRoot> {
        let uri = AtUri::parse(uri_str)?;
        let Some(row) = self.store.get_post(uri_str)? else {
            return Ok(ReplyParentOrRoot::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            }));
        };
        if self.labels.is_redacted(&row.uri) || self.labels.is_redacted(&row.author_did) {
            return Ok(ReplyParentOrRoot::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            }));
        }
        if let Some(viewer) = self.viewer
            && resolve_block_status(self.store, viewer, &row.author_did)?.is_blocked()
        {
            let author_did = Did::parse(&row.author_did)?;
            let author_viewer = self.hydrate_actor_viewer(&author_did, false)?;
            return Ok(ReplyParentOrRoot::BlockedPost(BlockedPost {
                uri,
                blocked: true,
                author: BlockedAuthor {
                    did: author_did,
                    viewer: author_viewer,
                },
            }));
        }
        match self.hydrate_post(&row, 1)? {
            Some(pv) => Ok(ReplyParentOrRoot::PostView(Box::new(pv))),
            None => Ok(ReplyParentOrRoot::NotFoundPost(NotFoundPost {
                uri,
                not_found: true,
            })),
        }
    }

    fn hydrate_post_viewer(
        &self,
        post: &PostRow,
        root_uri: &str,
        root_post: Option<&PostRow>,
        threadgate: Option<&ThreadgateRow>,
        postgate: Option<&crate::store::PostgateRow>,
    ) -> AppViewResult<Option<PostViewerState>> {
        let Some(viewer) = self.viewer else {
            return Ok(None);
        };
        let like = self
            .store
            .find_like_uri(viewer.as_str(), &post.uri)?
            .and_then(|u| AtUri::parse(&u).ok());
        let repost = self
            .store
            .find_repost_uri(viewer.as_str(), &post.uri)?
            .and_then(|u| AtUri::parse(&u).ok());
        let bookmarked = self.store.is_bookmarked(viewer, &post.uri)?;
        let thread_muted = self.store.is_thread_muted(viewer, root_uri)?;
        let reply_disabled = match (threadgate, root_post) {
            (Some(tg), Some(rp)) => {
                !can_reply_under_threadgate(self.store, tg, rp, viewer.as_str())?
            }
            _ => false,
        };
        let embedding_disabled = postgate
            .map(|pg| is_embedding_disabled_by_postgate(pg, &post.author_did, Some(viewer)))
            .unwrap_or(false);
        let pinned = self
            .store
            .get_actor(&post.author_did)?
            .and_then(|a| a.pinned_post_uri)
            .is_some_and(|p| p == post.uri);

        Ok(Some(PostViewerState {
            repost,
            like,
            bookmarked: Some(bookmarked),
            thread_muted: Some(thread_muted),
            reply_disabled: Some(reply_disabled),
            embedding_disabled: Some(embedding_disabled),
            pinned: if pinned { Some(true) } else { None },
        }))
    }

    fn hydrate_threadgate_view(&self, row: &ThreadgateRow) -> AppViewResult<ThreadgateView> {
        let uri = AtUri::parse(&row.uri).ok();
        let cid = CidV1::from_str(&row.cid).ok();
        let record: Option<serde_json::Value> = serde_json::from_str(&row.record_json).ok();
        let mut lists = Vec::new();
        if let Ok(parsed) = serde_json::from_str::<ThreadgateRecord>(&row.record_json)
            && let Some(rules) = parsed.allow
        {
            for rule in rules {
                if let atproto_core::lexicon::app_bsky::feed::ThreadgateAllowRule::ListRule { list } = rule
                    && let Some(lrow) = self.store.get_list(list.as_str())?
                {
                    lists.push(self.hydrate_list_basic(&lrow)?);
                }
            }
        }
        Ok(ThreadgateView {
            uri,
            cid,
            record,
            lists: Some(lists),
        })
    }

    fn hydrate_record_embed(
        &self,
        author_did: &Did,
        quoting_post_uri: &str,
        embed: &RecordEmbed,
        depth: u8,
    ) -> AppViewResult<Option<EmbedView>> {
        match embed {
            RecordEmbed::Images(imgs) => Ok(Some(EmbedView::Images(EmbedImagesView {
                images: imgs
                    .images
                    .iter()
                    .map(|img| EmbedImageView {
                        thumb: build_image_url(
                            self.service_url,
                            ImagePreset::FeedThumbnail,
                            author_did,
                            &img.image.ref_cid,
                        ),
                        fullsize: build_image_url(
                            self.service_url,
                            ImagePreset::FeedFullsize,
                            author_did,
                            &img.image.ref_cid,
                        ),
                        alt: img.alt.clone(),
                        aspect_ratio: img.aspect_ratio,
                    })
                    .collect(),
            }))),
            RecordEmbed::Gallery(gal) => Ok(Some(EmbedView::Gallery(EmbedGalleryView {
                images: gal
                    .images
                    .iter()
                    .map(|img| EmbedImageView {
                        thumb: build_image_url(
                            self.service_url,
                            ImagePreset::FeedThumbnail,
                            author_did,
                            &img.image.ref_cid,
                        ),
                        fullsize: build_image_url(
                            self.service_url,
                            ImagePreset::FeedFullsize,
                            author_did,
                            &img.image.ref_cid,
                        ),
                        alt: img.alt.clone(),
                        aspect_ratio: img.aspect_ratio,
                    })
                    .collect(),
            }))),
            RecordEmbed::External(ext) => Ok(Some(EmbedView::External(EmbedExternalView {
                external: EmbedExternalViewObject {
                    uri: ext.external.uri.clone(),
                    title: ext.external.title.clone(),
                    description: ext.external.description.clone(),
                    thumb: ext.external.thumb.as_ref().map(|b| {
                        build_image_url(
                            self.service_url,
                            ImagePreset::FeedThumbnail,
                            author_did,
                            &b.ref_cid,
                        )
                    }),
                },
            }))),
            RecordEmbed::Video(vid) => Ok(Some(EmbedView::Video(EmbedVideoView {
                cid: vid.video.ref_cid.clone(),
                playlist: format!(
                    "{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}",
                    self.service_url.trim_end_matches('/'),
                    author_did,
                    vid.video.ref_cid
                ),
                thumbnail: Some(build_image_url(
                    self.service_url,
                    ImagePreset::FeedThumbnail,
                    author_did,
                    &vid.video.ref_cid,
                )),
                alt: vid.alt.clone(),
                aspect_ratio: vid.aspect_ratio,
                presentation: vid.presentation.clone(),
            }))),
            RecordEmbed::Record(rec) => {
                let union = self.hydrate_embedded_record_union(
                    &rec.record.uri,
                    quoting_post_uri,
                    author_did,
                    depth,
                )?;
                Ok(Some(EmbedView::Record(EmbedRecordView { record: union })))
            }
            RecordEmbed::RecordWithMedia(rwm) => {
                let union = self.hydrate_embedded_record_union(
                    &rwm.record.record.uri,
                    quoting_post_uri,
                    author_did,
                    depth,
                )?;
                let media_view = match &rwm.media {
                    EmbedMedia::Images(imgs) => EmbedMediaView::Images(EmbedImagesView {
                        images: imgs
                            .images
                            .iter()
                            .map(|img| EmbedImageView {
                                thumb: build_image_url(
                                    self.service_url,
                                    ImagePreset::FeedThumbnail,
                                    author_did,
                                    &img.image.ref_cid,
                                ),
                                fullsize: build_image_url(
                                    self.service_url,
                                    ImagePreset::FeedFullsize,
                                    author_did,
                                    &img.image.ref_cid,
                                ),
                                alt: img.alt.clone(),
                                aspect_ratio: img.aspect_ratio,
                            })
                            .collect(),
                    }),
                    EmbedMedia::Gallery(gal) => EmbedMediaView::Gallery(EmbedGalleryView {
                        images: gal
                            .images
                            .iter()
                            .map(|img| EmbedImageView {
                                thumb: build_image_url(
                                    self.service_url,
                                    ImagePreset::FeedThumbnail,
                                    author_did,
                                    &img.image.ref_cid,
                                ),
                                fullsize: build_image_url(
                                    self.service_url,
                                    ImagePreset::FeedFullsize,
                                    author_did,
                                    &img.image.ref_cid,
                                ),
                                alt: img.alt.clone(),
                                aspect_ratio: img.aspect_ratio,
                            })
                            .collect(),
                    }),
                    EmbedMedia::External(ext) => EmbedMediaView::External(EmbedExternalView {
                        external: EmbedExternalViewObject {
                            uri: ext.external.uri.clone(),
                            title: ext.external.title.clone(),
                            description: ext.external.description.clone(),
                            thumb: ext.external.thumb.as_ref().map(|b| {
                                build_image_url(
                                    self.service_url,
                                    ImagePreset::FeedThumbnail,
                                    author_did,
                                    &b.ref_cid,
                                )
                            }),
                        },
                    }),
                    EmbedMedia::Video(vid) => EmbedMediaView::Video(EmbedVideoView {
                        cid: vid.video.ref_cid.clone(),
                        playlist: format!(
                            "{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}",
                            self.service_url.trim_end_matches('/'),
                            author_did,
                            vid.video.ref_cid
                        ),
                        thumbnail: Some(build_image_url(
                            self.service_url,
                            ImagePreset::FeedThumbnail,
                            author_did,
                            &vid.video.ref_cid,
                        )),
                        alt: vid.alt.clone(),
                        aspect_ratio: vid.aspect_ratio,
                        presentation: vid.presentation.clone(),
                    }),
                };
                Ok(Some(EmbedView::RecordWithMedia(EmbedRecordWithMediaView {
                    record: EmbedRecordView { record: union },
                    media: Box::new(media_view),
                })))
            }
        }
    }

    fn hydrate_embedded_record_union(
        &self,
        target_uri: &AtUri,
        quoting_post_uri: &str,
        quoting_author_did: &Did,
        depth: u8,
    ) -> AppViewResult<EmbedRecordViewUnion> {
        let collection = target_uri.collection().map(|c| c.as_str()).unwrap_or("");
        match collection {
            "app.bsky.feed.post" => {
                let postgate = self.store.get_postgate(target_uri.as_str())?;
                if let Some(ref pg) = postgate
                    && is_quote_detached_by_postgate(pg, quoting_post_uri)
                {
                    return Ok(EmbedRecordViewUnion::ViewDetached(ViewDetached {
                        uri: target_uri.clone(),
                        detached: true,
                    }));
                }
                let Some(row) = self.store.get_post(target_uri.as_str())? else {
                    return Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                        uri: target_uri.clone(),
                        not_found: true,
                    }));
                };
                if let Some(ref pg) = postgate
                    && is_embedding_disabled_by_postgate(
                        pg,
                        &row.author_did,
                        Some(quoting_author_did),
                    )
                {
                    return Ok(EmbedRecordViewUnion::ViewDetached(ViewDetached {
                        uri: target_uri.clone(),
                        detached: true,
                    }));
                }
                if self.labels.is_redacted(&row.uri) || self.labels.is_redacted(&row.author_did) {
                    return Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                        uri: target_uri.clone(),
                        not_found: true,
                    }));
                }
                let author_to_author_blocked =
                    resolve_block_status(self.store, quoting_author_did, &row.author_did)?
                        .is_blocked();
                let viewer_blocked = match self.viewer {
                    Some(viewer) => {
                        resolve_block_status(self.store, viewer, &row.author_did)?.is_blocked()
                    }
                    None => false,
                };
                if author_to_author_blocked || viewer_blocked {
                    let author_did = Did::parse(&row.author_did)?;
                    let author_viewer = self.hydrate_actor_viewer(&author_did, false)?;
                    return Ok(EmbedRecordViewUnion::ViewBlocked(ViewBlocked {
                        uri: target_uri.clone(),
                        blocked: true,
                        author: BlockedAuthor {
                            did: author_did,
                            viewer: author_viewer,
                        },
                    }));
                }
                let cid = CidV1::from_str(&row.cid)?;
                let author_did = Did::parse(&row.author_did)?;
                let author = self.hydrate_profile_basic_or_stub(&row.author_did)?;
                let value: serde_json::Value = serde_json::from_str(&row.record_json)?;
                let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
                let created_at = Datetime::parse(&row.created_at).unwrap_or_else(|_| indexed_at.clone());
                let labels = self.labels.labels_for_subject(
                    &row.uri,
                    row.self_labels_json.as_deref(),
                    &author_did,
                    Some(cid.clone()),
                    created_at,
                );
                let nested_embeds = if depth == 0 {
                    if let Ok(parsed) = serde_json::from_value::<PostRecord>(value.clone()) {
                        match parsed.embed {
                            Some(ref sub_emb) => self
                                .hydrate_record_embed(&author_did, &row.uri, sub_emb, depth + 1)?
                                .map(|v| vec![v]),
                            None => None,
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                Ok(EmbedRecordViewUnion::ViewRecord(Box::new(ViewRecord {
                    uri: target_uri.clone(),
                    cid,
                    author,
                    value,
                    labels: Some(labels),
                    reply_count: Some(row.reply_count.max(0) as u64),
                    repost_count: Some(row.repost_count.max(0) as u64),
                    like_count: Some(row.like_count.max(0) as u64),
                    quote_count: Some(row.quote_count.max(0) as u64),
                    embeds: nested_embeds,
                    indexed_at,
                })))
            }
            "app.bsky.feed.generator" => match self.store.get_feed_generator(target_uri.as_str())? {
                Some(fg) => Ok(EmbedRecordViewUnion::GeneratorView(Box::new(
                    self.hydrate_generator(&fg)?,
                ))),
                None => Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                    uri: target_uri.clone(),
                    not_found: true,
                })),
            },
            "app.bsky.graph.list" => match self.store.get_list(target_uri.as_str())? {
                Some(l) => Ok(EmbedRecordViewUnion::ListView(Box::new(
                    self.hydrate_list(&l)?,
                ))),
                None => Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                    uri: target_uri.clone(),
                    not_found: true,
                })),
            },
            "app.bsky.graph.starterpack" => match self.store.get_starter_pack(target_uri.as_str())? {
                Some(sp) => Ok(EmbedRecordViewUnion::StarterPackViewBasic(Box::new(
                    self.hydrate_starter_pack_basic(&sp)?,
                ))),
                None => Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                    uri: target_uri.clone(),
                    not_found: true,
                })),
            },
            "app.bsky.labeler.service" => {
                let did_str = target_uri
                    .authority()
                    .as_did()
                    .map(|d| d.as_str())
                    .unwrap_or("");
                match self.store.get_labeler_service(did_str)? {
                    Some(ls) => match self.hydrate_labeler_service(&ls, false)? {
                        LabelerServiceViewUnion::LabelerView(v) => {
                            Ok(EmbedRecordViewUnion::LabelerView(v))
                        }
                        LabelerServiceViewUnion::LabelerViewDetailed(_) => unreachable!(),
                    },
                    None => Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                        uri: target_uri.clone(),
                        not_found: true,
                    })),
                }
            }
            _ => Ok(EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                uri: target_uri.clone(),
                not_found: true,
            })),
        }
    }

    fn hydrate_list_viewer(&self, list_uri: &str) -> AppViewResult<Option<ListViewerState>> {
        let Some(viewer) = self.viewer else {
            return Ok(None);
        };
        let muted = self.store.is_list_muted(viewer, list_uri)?;
        let blocked = self
            .store
            .find_listblock_uri(viewer.as_str(), list_uri)?
            .and_then(|u| AtUri::parse(&u).ok());
        Ok(Some(ListViewerState {
            muted: Some(muted),
            blocked,
        }))
    }

    fn hydrate_verification(
        &self,
        did: &str,
        handle: &str,
        display_name: Option<&str>,
    ) -> AppViewResult<Option<VerificationState>> {
        let is_trusted_verifier = Did::parse(did)
            .ok()
            .is_some_and(|d| self.trusted_verifiers.contains(&d));
        let rows = self.store.get_verifications_for_subject(did)?;
        let mut views = Vec::new();
        let mut any_valid = false;
        for r in rows {
            if let (Ok(issuer), Ok(uri), Ok(created_at)) = (
                Did::parse(&r.issuer_did),
                AtUri::parse(&r.uri),
                Datetime::parse(&r.created_at),
            ) {
                if !self.trusted_verifiers.contains(&issuer) {
                    continue;
                }
                let handle_ok = r.handle.eq_ignore_ascii_case(handle);
                let name_ok = display_name.is_none_or(|dn| dn == r.display_name);
                let is_valid = handle_ok && name_ok;
                if is_valid {
                    any_valid = true;
                }
                views.push(VerificationView {
                    issuer,
                    uri,
                    is_valid,
                    created_at,
                });
            }
        }
        if views.is_empty() && !is_trusted_verifier {
            return Ok(None);
        }
        let verified_status = if views.is_empty() {
            "none"
        } else if any_valid {
            "valid"
        } else {
            "invalid"
        };
        Ok(Some(VerificationState {
            verifications: views,
            verified_status: verified_status.to_owned(),
            trusted_verifier_status: if is_trusted_verifier { "valid" } else { "none" }.to_owned(),
        }))
    }

    fn hydrate_actor_status(&self, did: &Did) -> AppViewResult<Option<StatusView>> {
        let Some(row) = self.store.get_actor_status(did.as_str())? else {
            return Ok(None);
        };
        let record: serde_json::Value = serde_json::from_str(&row.record_json)?;
        let created = Datetime::parse(&row.created_at).unwrap_or_else(|_| Datetime::now());
        let expires_at = row.duration_minutes.map(|mins| {
            Datetime::from_utc(created.to_utc_chrono() + ChronoDuration::minutes(i64::from(mins)))
        });
        let is_active = expires_at
            .as_ref()
            .map(|exp| exp.to_utc_chrono() > Utc::now())
            .unwrap_or(true);
        let embed = if let Ok(rec) = serde_json::from_value::<StatusRecord>(record.clone()) {
            match rec.embed {
                Some(ref emb) => self.hydrate_record_embed(did, did.as_str(), emb, 1)?,
                None => None,
            }
        } else {
            None
        };
        Ok(Some(StatusView {
            status: row.status,
            record,
            embed,
            expires_at,
            is_active: Some(is_active),
        }))
    }

    pub fn hydrate_profile_or_stub(&self, did_str: &str) -> AppViewResult<ProfileView> {
        if let Some(p) = self.hydrate_profile(did_str)? {
            return Ok(p);
        }
        let did = Did::parse(did_str)?;
        Ok(ProfileView {
            did,
            handle: Handle::invalid(),
            display_name: None,
            pronouns: None,
            description: None,
            avatar: None,
            associated: None,
            indexed_at: None,
            created_at: None,
            viewer: None,
            labels: Some(Vec::new()),
            verification: None,
            status: None,
        })
    }

    pub fn hydrate_profile_basic_or_stub(&self, did_str: &str) -> AppViewResult<ProfileViewBasic> {
        if let Some(p) = self.hydrate_profile_basic(did_str)? {
            return Ok(p);
        }
        let did = Did::parse(did_str)?;
        Ok(ProfileViewBasic {
            did,
            handle: Handle::invalid(),
            display_name: None,
            pronouns: None,
            avatar: None,
            associated: None,
            viewer: None,
            labels: Some(Vec::new()),
            created_at: None,
            verification: None,
            status: None,
        })
    }

    fn opt_image_url(&self, preset: ImagePreset, did: &Did, cid_str: Option<&str>) -> Option<String> {
        let raw = cid_str?;
        let cid = CidV1::from_str(raw).ok()?;
        Some(build_image_url(self.service_url, preset, did, &cid))
    }
}

fn build_profile_associated(actor: &ActorRow) -> Option<ProfileAssociated> {
    Some(ProfileAssociated {
        lists: Some(actor.lists_count.max(0) as u64),
        feedgens: Some(actor.feedgens_count.max(0) as u64),
        starter_packs: Some(actor.starter_packs_count.max(0) as u64),
        labeler: Some(actor.is_labeler),
        chat: actor
            .chat_allow_incoming
            .as_ref()
            .map(|a| ProfileAssociatedChat {
                allow_incoming: a.clone(),
            }),
        activity_subscription: actor.notif_allow_subscriptions.as_ref().map(|a| {
            ProfileAssociatedActivitySubscription {
                allow_subscriptions: a.clone(),
            }
        }),
    })
}

fn parse_list_purpose(raw: &str) -> ListPurpose {
    match raw {
        "app.bsky.graph.defs#modlist" => ListPurpose::ModList,
        "app.bsky.graph.defs#referencelist" => ListPurpose::ReferenceList,
        _ => ListPurpose::CurateList,
    }
}
