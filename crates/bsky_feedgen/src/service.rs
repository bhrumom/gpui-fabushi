//! Core `FeedGenService` orchestrating Jetstream ingestion, custom feed registry, and skeleton serving.

use std::sync::{Arc, RwLock};

use chrono::Utc;
use tokio::sync::broadcast;

use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::app_bsky::actor::ProfileRecord;
use atproto_core::lexicon::app_bsky::embed::{EmbedMedia, RecordEmbed};
use atproto_core::lexicon::app_bsky::feed::{
    DescribeFeedGeneratorFeed, DescribeFeedGeneratorLinks, DescribeFeedGeneratorOutput,
    GeneratorRecord, GetFeedSkeletonOutput, LikeRecord, PostRecord, RepostRecord,
    SendInteractionsInput,
};
use atproto_core::lexicon::app_bsky::graph::FollowRecord;
use atproto_core::lexicon::app_bsky::richtext::FacetFeature;
use atproto_core::lexicon::com_atproto::label::RecordLabels;
use atproto_core::lexicon::com_atproto::sync::{JetstreamEvent, JetstreamEventKind};
use atproto_core::lexicon::fabushi_bot::{
    BOT_DECLARATION_COLLECTION, BotDeclaration, CREATION_ITEM_COLLECTION, CreationItem,
    CreationReviewStatus,
};
use atproto_core::syntax::{AtUri, Did, DidDocument};

use crate::algos::{
    BuiltInFeedKind, CustomFeedSpec, infer_custom_feed_spec, run_bot_showcase, run_custom_feed,
    run_discover, run_popular_with_friends, run_topic_feed,
};
use crate::auth::{FeedGenAuthRegistry, FeedGenKeyResolver, SessionValidator};
use crate::config::FeedGenConfig;
use crate::error::{FeedGenError, FeedGenResult};
use crate::math::{blend_interest_vector, embed_text_64, interaction_affinity_delta};
use crate::store::{FeedGenStore, IndexedPost, ViewerProfileSnapshot};

/// Pluggable callback verifying that an `app.fabushi.creation.item` AT-URI carries a valid
/// cryptographically signed Ozone `"creation-approved"` label before surfacing in FeedGen.
pub type CreationApprovalVerifier = Arc<dyn Fn(&str) -> bool + Send + Sync>;

struct FeedGenInner {
    config: FeedGenConfig,
    store: FeedGenStore,
    auth: FeedGenAuthRegistry,
    creation_approval_verifier: RwLock<Option<CreationApprovalVerifier>>,
}

/// Cloneable Bluesky Custom Feed Generator service handle (`BSKY-F14`).
#[derive(Clone)]
pub struct FeedGenService {
    inner: Arc<FeedGenInner>,
}

impl FeedGenService {
    /// Initializes a new [`FeedGenService`] backed by SQLite WAL.
    pub fn new(config: FeedGenConfig) -> FeedGenResult<Self> {
        let store = if config.db_path.as_os_str().is_empty()
            || config.db_path.to_str() == Some(":memory:")
        {
            FeedGenStore::open_in_memory()?
        } else {
            FeedGenStore::open(&config.db_path)?
        };
        let auth = FeedGenAuthRegistry::new(config.jwt_secret.clone(), config.allow_dev_access_jwt);
        Ok(Self {
            inner: Arc::new(FeedGenInner {
                config,
                store,
                auth,
                creation_approval_verifier: RwLock::new(None),
            }),
        })
    }

    /// Builds the Axum 0.8 HTTP router serving all Feed Generator endpoints.
    pub fn router(&self) -> axum::Router {
        crate::http::build_router(self.clone())
    }

    pub fn config(&self) -> &FeedGenConfig {
        &self.inner.config
    }

    pub fn store(&self) -> &FeedGenStore {
        &self.inner.store
    }

    pub fn did_document(&self) -> DidDocument {
        self.inner.config.did_document()
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.inner.auth.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.inner.auth.register_verifying_key(did, key);
    }

    pub fn set_key_resolver(&self, resolver: FeedGenKeyResolver) {
        self.inner.auth.set_key_resolver(resolver);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.inner.auth.set_jwt_secret(secret);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.inner.auth.set_session_validator(validator);
    }

    pub fn set_creation_approval_verifier(&self, verifier: CreationApprovalVerifier) {
        *self
            .inner
            .creation_approval_verifier
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(verifier);
    }

    fn is_creation_approved_by_labeler(&self, uri: &str) -> bool {
        match self
            .inner
            .creation_approval_verifier
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(verifier) => verifier(uri),
            None => true,
        }
    }

    pub fn authenticate_optional(
        &self,
        auth_header: Option<&str>,
        expected_lxm: Option<&str>,
    ) -> FeedGenResult<Option<Did>> {
        self.inner.auth.authenticate_optional(
            auth_header,
            &self.inner.config.service_did,
            expected_lxm,
        )
    }

    pub fn authenticate_required(
        &self,
        auth_header: Option<&str>,
        expected_lxm: Option<&str>,
    ) -> FeedGenResult<Did> {
        self.inner.auth.authenticate_required(
            auth_header,
            &self.inner.config.service_did,
            expected_lxm,
        )
    }

    /// Registers (or updates) a dynamic custom feed immediately without service restart.
    pub fn register_custom_feed(&self, spec: CustomFeedSpec) -> FeedGenResult<()> {
        self.inner.store.upsert_custom_feed(&spec)
    }

    /// Unregisters a dynamic custom feed immediately.
    pub fn unregister_custom_feed(&self, uri: &AtUri) -> FeedGenResult<bool> {
        self.inner.store.delete_custom_feed(uri)
    }

    /// Marks an account's bot status directly (e.g., when Ozone applies or negates `"bot"`).
    pub fn mark_bot_actor(
        &self,
        did: &Did,
        has_bot_label: Option<bool>,
        has_declaration: Option<bool>,
        bot_model: Option<&str>,
    ) -> FeedGenResult<()> {
        self.inner.store.upsert_bot_actor(
            did,
            has_bot_label,
            has_declaration,
            bot_model,
            Utc::now().timestamp_millis(),
        )
    }

    /// Spawns a background Tokio task consuming `JetstreamEvent`s from a Relay broadcast channel.
    pub fn spawn_jetstream_consumer(
        &self,
        mut rx: broadcast::Receiver<JetstreamEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        if let Err(err) = svc.ingest_jetstream_event(&event) {
                            tracing::warn!(error = %err, "bsky_feedgen failed to ingest Jetstream event");
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "bsky_feedgen Jetstream consumer lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }

    /// Ingests a single [`JetstreamEvent`] into the Feed Generator materialized SQLite tables.
    pub fn ingest_jetstream_event(&self, event: &JetstreamEvent) -> FeedGenResult<()> {
        if event.kind != JetstreamEventKind::Commit {
            return Ok(());
        }
        let Some(commit) = &event.commit else {
            return Ok(());
        };
        let uri_str = format!(
            "at://{}/{}/{}",
            event.did.as_str(),
            commit.collection.as_str(),
            commit.rkey.as_str()
        );
        let event_ms = if event.time_us > 0 {
            event.time_us / 1_000
        } else {
            Utc::now().timestamp_millis()
        };
        let is_delete = commit.operation == "delete";

        match commit.collection.as_str() {
            PostRecord::COLLECTION => {
                if is_delete {
                    self.inner.store.delete_post(&uri_str)?;
                } else if let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<PostRecord>(val.clone())
                {
                    let cid_str = commit
                        .cid
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| format!("rev-{}", commit.rev.as_str()));
                    let tags = extract_post_tags(&rec);
                    let langs: Vec<String> = rec
                        .langs
                        .as_ref()
                        .map(|ls| ls.iter().map(|l| l.as_str().to_owned()).collect())
                        .unwrap_or_default();
                    let has_creation_verifier = self
                        .inner
                        .creation_approval_verifier
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some();
                    let (has_media, quote_uri, is_creation_ref) =
                        inspect_post_embed(&rec, &tags, has_creation_verifier);
                    let (reply_root_uri, reply_parent_uri) = match &rec.reply {
                        Some(r) => (
                            Some(r.root.uri.as_str().to_owned()),
                            Some(r.parent.uri.as_str().to_owned()),
                        ),
                        None => (None, None),
                    };
                    if has_bot_self_label(rec.labels.as_ref()) {
                        self.inner.store.upsert_bot_actor(
                            &event.did,
                            Some(true),
                            None,
                            None,
                            event_ms,
                        )?;
                    }
                    let created_at_ms = rec.created_at.to_utc_chrono().timestamp_millis();
                    let embed_input = if tags.is_empty() {
                        rec.text.clone()
                    } else {
                        format!("{} {}", rec.text, tags.join(" "))
                    };
                    let reply_target_for_interest = reply_parent_uri.clone();
                    let quote_target_for_interest = quote_uri.clone();
                    let post = IndexedPost {
                        uri: uri_str,
                        cid: cid_str,
                        author_did: event.did.as_str().to_owned(),
                        text: rec.text,
                        tags,
                        langs,
                        has_media,
                        is_creation_ref,
                        reply_root_uri,
                        reply_parent_uri,
                        quote_uri,
                        like_count: 0,
                        repost_count: 0,
                        reply_count: 0,
                        quote_count: 0,
                        created_at_ms,
                        indexed_at_ms: event_ms,
                        embedding: embed_text_64(&embed_input),
                    };
                    self.inner.store.upsert_post(&post)?;
                    if let Some(ref target_uri) = reply_target_for_interest {
                        self.update_viewer_interest_for_post(&event.did, target_uri, 2.0, event_ms)?;
                    }
                    if let Some(ref target_uri) = quote_target_for_interest {
                        self.update_viewer_interest_for_post(&event.did, target_uri, 2.2, event_ms)?;
                    }
                }
            }
            LikeRecord::COLLECTION => {
                if is_delete {
                    if let Some(subject_uri) =
                        self.inner.store.delete_like_returning_subject(&uri_str)?
                    {
                        self.update_viewer_interest_for_post(
                            &event.did,
                            &subject_uri,
                            -0.5,
                            event_ms,
                        )?;
                    }
                } else if let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<LikeRecord>(val.clone())
                {
                    let ts = rec.created_at.to_utc_chrono().timestamp_millis();
                    let subject_uri = rec.subject.uri.as_str();
                    self.inner.store.upsert_like(
                        &uri_str,
                        event.did.as_str(),
                        subject_uri,
                        ts,
                    )?;
                    self.update_viewer_interest_for_post(&event.did, subject_uri, 1.0, ts)?;
                }
            }
            RepostRecord::COLLECTION => {
                if is_delete {
                    if let Some(subject_uri) =
                        self.inner.store.delete_repost_returning_subject(&uri_str)?
                    {
                        self.update_viewer_interest_for_post(
                            &event.did,
                            &subject_uri,
                            -1.0,
                            event_ms,
                        )?;
                    }
                } else if let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<RepostRecord>(val.clone())
                {
                    let ts = rec.created_at.to_utc_chrono().timestamp_millis();
                    let subject_uri = rec.subject.uri.as_str();
                    self.inner.store.upsert_repost(
                        &uri_str,
                        event.did.as_str(),
                        subject_uri,
                        ts,
                    )?;
                    self.update_viewer_interest_for_post(&event.did, subject_uri, 2.5, ts)?;
                }
            }
            FollowRecord::COLLECTION => {
                if is_delete {
                    self.inner.store.delete_follow(&uri_str)?;
                } else if let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<FollowRecord>(val.clone())
                {
                    let ts = rec.created_at.to_utc_chrono().timestamp_millis();
                    self.inner.store.upsert_follow(
                        &uri_str,
                        event.did.as_str(),
                        rec.subject.as_str(),
                        ts,
                    )?;
                }
            }
            ProfileRecord::COLLECTION => {
                if !is_delete
                    && let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<ProfileRecord>(val.clone())
                {
                    let is_bot = has_bot_self_label(rec.labels.as_ref());
                    if is_bot {
                        self.inner.store.upsert_bot_actor(
                            &event.did,
                            Some(true),
                            None,
                            None,
                            event_ms,
                        )?;
                    }
                }
            }
            BOT_DECLARATION_COLLECTION => {
                if is_delete {
                    self.inner.store.upsert_bot_actor(
                        &event.did,
                        None,
                        Some(false),
                        None,
                        event_ms,
                    )?;
                } else if let Some(val) = &commit.record
                    && let Ok(decl) = serde_json::from_value::<BotDeclaration>(val.clone())
                {
                    self.inner.store.upsert_bot_actor(
                        &event.did,
                        None,
                        Some(true),
                        decl.bot_model.as_deref(),
                        event_ms,
                    )?;
                }
            }
            CREATION_ITEM_COLLECTION => {
                if is_delete {
                    self.inner.store.delete_creation_item(&uri_str)?;
                } else if let Some(val) = &commit.record
                    && let Ok(item) = serde_json::from_value::<CreationItem>(val.clone())
                {
                    if item.review_status != CreationReviewStatus::Approved
                        || !self.is_creation_approved_by_labeler(&uri_str)
                    {
                        self.inner.store.delete_creation_item(&uri_str)?;
                        return Ok(());
                    }
                    let kind_str = serde_json::to_string(&item.kind)
                        .unwrap_or_else(|_| "\"app\"".to_owned())
                        .trim_matches('"')
                        .to_owned();
                    let ts = item.created_at.to_utc_chrono().timestamp_millis();
                    let author_did_str = item
                        .author_did
                        .as_ref()
                        .map(|d| d.as_str())
                        .unwrap_or(event.did.as_str());
                    self.inner.store.upsert_creation_item(
                        &uri_str,
                        author_did_str,
                        item.bot_did.as_ref().map(|d| d.as_str()),
                        &kind_str,
                        &item.title,
                        &item.tags,
                        ts,
                    )?;
                }
            }
            GeneratorRecord::COLLECTION => {
                let uri = AtUri::parse(&uri_str)?;
                if is_delete {
                    let _ = self.inner.store.delete_custom_feed(&uri)?;
                } else if let Some(val) = &commit.record
                    && let Ok(rec) = serde_json::from_value::<GeneratorRecord>(val.clone())
                    && rec.did == self.inner.config.service_did
                {
                    let ts = rec.created_at.to_utc_chrono().timestamp_millis();
                    let spec = infer_custom_feed_spec(
                        uri,
                        event.did.clone(),
                        commit.rkey.as_str(),
                        &rec,
                        ts,
                    );
                    self.inner.store.upsert_custom_feed(&spec)?;
                }
            }
            _ => {}
        }

        Ok(())
    }

    /// Returns `app.bsky.feed.describeFeedGenerator` advertising all built-in + registered custom feeds.
    pub fn describe_feed_generator(&self) -> DescribeFeedGeneratorOutput {
        let pub_did = self.inner.config.publisher_did.as_str();
        let mut feeds = Vec::new();
        for rkey in ["discover", "popular-with-friends", "bot-showcase"] {
            if let Ok(uri) = AtUri::parse(&format!(
                "at://{pub_did}/{}/{rkey}",
                GeneratorRecord::COLLECTION
            )) {
                feeds.push(DescribeFeedGeneratorFeed { uri });
            }
        }
        if let Ok(customs) = self.inner.store.list_custom_feeds() {
            for spec in customs {
                if !feeds.iter().any(|f| f.uri == spec.uri) {
                    feeds.push(DescribeFeedGeneratorFeed { uri: spec.uri });
                }
            }
        }
        let links = if self.inner.config.privacy_policy_url.is_some()
            || self.inner.config.terms_of_service_url.is_some()
        {
            Some(DescribeFeedGeneratorLinks {
                privacy_policy: self.inner.config.privacy_policy_url.clone(),
                terms_of_service: self.inner.config.terms_of_service_url.clone(),
            })
        } else {
            None
        };
        DescribeFeedGeneratorOutput {
            did: self.inner.config.service_did.clone(),
            feeds,
            links,
        }
    }

    /// Direct programmatic handler for `app.bsky.feed.getFeedSkeleton` (used by HTTP and `bsky_appview`).
    pub fn get_feed_skeleton_direct(
        &self,
        feed: &AtUri,
        viewer: Option<&Did>,
        limit: usize,
        cursor: Option<&str>,
    ) -> FeedGenResult<GetFeedSkeletonOutput> {
        if limit == 0 || limit > 100 {
            return Err(FeedGenError::InvalidRequest(format!(
                "limit {limit} must be between 1 and 100"
            )));
        }
        let collection = feed.collection().map(|c| c.as_str()).unwrap_or("");
        if collection != GeneratorRecord::COLLECTION {
            return Err(FeedGenError::UnknownFeed(format!(
                "feed URI '{feed}' must use collection '{}'",
                GeneratorRecord::COLLECTION
            )));
        }
        let Some(rkey) = feed.rkey().map(|r| r.as_str()) else {
            return Err(FeedGenError::UnknownFeed(format!(
                "feed URI '{feed}' is missing rkey"
            )));
        };

        // 1. Dynamically registered user/bot custom feeds take precedence for exact URI matches.
        if let Some(spec) = self.inner.store.get_custom_feed(feed)? {
            return run_custom_feed(&self.inner.store, &spec, viewer, limit, cursor);
        }

        // 2. Built-in feeds owned by publisher_did or service_did.
        let auth_matches_local = feed.authority().as_did().is_some_and(|d| {
            d == &self.inner.config.publisher_did || d == &self.inner.config.service_did
        });
        if auth_matches_local
            && let Some(kind) = BuiltInFeedKind::from_rkey(rkey)
        {
            return match kind {
                BuiltInFeedKind::Discover => {
                    run_discover(&self.inner.store, viewer, limit, cursor)
                }
                BuiltInFeedKind::PopularWithFriends => {
                    run_popular_with_friends(&self.inner.store, viewer, limit, cursor)
                }
                BuiltInFeedKind::BotShowcase => {
                    run_bot_showcase(&self.inner.store, viewer, limit, cursor)
                }
                BuiltInFeedKind::Topic(slug) => {
                    run_topic_feed(&self.inner.store, &slug, limit, cursor)
                }
            };
        }

        Err(FeedGenError::UnknownFeed(format!(
            "feed '{feed}' is not served by this generator"
        )))
    }

    /// Direct programmatic handler for `app.bsky.feed.sendInteractions`.
    pub fn send_interactions_direct(
        &self,
        viewer: &Did,
        input: &SendInteractionsInput,
    ) -> FeedGenResult<()> {
        let now_ms = Utc::now().timestamp_millis();
        let mut interest_vec = self.inner.store.get_viewer_interest_vector(viewer)?;
        let mut vec_changed = false;

        for item in &input.interactions {
            let Some(item_uri) = item.item.as_ref() else {
                continue;
            };
            let event_name = item.event.as_deref().unwrap_or("");
            if event_name.is_empty() {
                continue;
            }
            let (delta, _is_seen) = interaction_affinity_delta(event_name);
            self.inner.store.record_interaction(
                viewer,
                item_uri.as_str(),
                event_name,
                item.feed_context.as_deref(),
                item.req_id.as_deref(),
                delta,
                now_ms,
            )?;

            if delta.abs() > f64::EPSILON
                && let Some(post_emb) = self.inner.store.get_post_embedding(item_uri.as_str())?
            {
                let alpha = (delta * 0.08).clamp(-0.35, 0.35);
                interest_vec = blend_interest_vector(&interest_vec, &post_emb, alpha);
                vec_changed = true;
            }
        }

        if vec_changed {
            self.inner
                .store
                .save_viewer_interest_vector(viewer, &interest_vec, now_ms)?;
        }
        Ok(())
    }

    fn update_viewer_interest_for_post(
        &self,
        viewer: &Did,
        subject_uri: &str,
        delta: f64,
        now_ms: i64,
    ) -> FeedGenResult<()> {
        if !delta.is_finite() || delta.abs() <= f64::EPSILON {
            return Ok(());
        }
        let Some(post_emb) = self.inner.store.get_post_embedding(subject_uri)? else {
            return Ok(());
        };
        let current = self.inner.store.get_viewer_interest_vector(viewer)?;
        let alpha = (delta * 0.08).clamp(-0.35, 0.35);
        let updated = blend_interest_vector(&current, &post_emb, alpha);
        self.inner
            .store
            .save_viewer_interest_vector(viewer, &updated, now_ms)
    }

    /// Returns a viewer's aggregated ATProto/FeedGen profile snapshot (up to 32 items/tags/authors)
    /// for bridging FeedGen signals into `fabushi_harness`.
    pub fn get_viewer_profile_snapshot(&self, viewer: &Did) -> FeedGenResult<ViewerProfileSnapshot> {
        self.get_viewer_profile_snapshot_with_limit(viewer, Utc::now().timestamp_millis(), 32)
    }

    /// Returns a viewer's aggregated ATProto/FeedGen profile snapshot at explicit `now_ms` and `limit`.
    pub fn get_viewer_profile_snapshot_with_limit(
        &self,
        viewer: &Did,
        now_ms: i64,
        limit: usize,
    ) -> FeedGenResult<ViewerProfileSnapshot> {
        self.inner
            .store
            .get_viewer_profile_snapshot(viewer, now_ms, limit)
    }
}

fn has_bot_self_label(labels: Option<&RecordLabels>) -> bool {
    match labels {
        Some(RecordLabels::SelfLabels(sl)) => sl
            .values
            .iter()
            .any(|v| v.val.eq_ignore_ascii_case("bot")),
        None => false,
    }
}

fn extract_post_tags(rec: &PostRecord) -> Vec<String> {
    let mut tags = Vec::new();
    let mut push_unique = |raw: &str| {
        let clean = raw.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() && !tags.iter().any(|t: &String| t == &clean) {
            tags.push(clean);
        }
    };
    if let Some(rec_tags) = &rec.tags {
        for t in rec_tags {
            push_unique(t);
        }
    }
    if let Some(facets) = &rec.facets {
        for f in facets {
            for feat in &f.features {
                if let FacetFeature::Tag { tag } = feat {
                    push_unique(tag);
                }
            }
        }
    }
    for tok in rec.text.split_whitespace() {
        if let Some(rest) = tok.strip_prefix('#') {
            let trimmed = rest.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            push_unique(trimmed);
        }
    }
    tags
}

fn inspect_post_embed(
    rec: &PostRecord,
    tags: &[String],
    has_creation_verifier: bool,
) -> (bool, Option<String>, bool) {
    let mut has_media = false;
    let mut quote_uri: Option<String> = None;
    let mut is_creation_ref = !has_creation_verifier
        && (tags
            .iter()
            .any(|t| t == "creation" || t == "ai-creation" || t == "bot-creation")
            || rec.text.contains(CREATION_ITEM_COLLECTION));

    if let Some(embed) = &rec.embed {
        match embed {
            RecordEmbed::Images(_) | RecordEmbed::Video(_) | RecordEmbed::Gallery(_) => {
                has_media = true;
            }
            RecordEmbed::External(ext) => {
                has_media = true;
                if !has_creation_verifier
                    && (ext.external.uri.contains("/creations/")
                        || ext.external.uri.contains(CREATION_ITEM_COLLECTION))
                {
                    is_creation_ref = true;
                }
            }
            RecordEmbed::Record(er) => {
                let u = er.record.uri.as_str().to_owned();
                if !has_creation_verifier && u.contains(CREATION_ITEM_COLLECTION) {
                    is_creation_ref = true;
                }
                quote_uri = Some(u);
            }
            RecordEmbed::RecordWithMedia(rwm) => {
                has_media = true;
                let u = rwm.record.record.uri.as_str().to_owned();
                if !has_creation_verifier && u.contains(CREATION_ITEM_COLLECTION) {
                    is_creation_ref = true;
                }
                if !has_creation_verifier
                    && let EmbedMedia::External(ext) = &rwm.media
                    && (ext.external.uri.contains("/creations/")
                        || ext.external.uri.contains(CREATION_ITEM_COLLECTION))
                {
                    is_creation_ref = true;
                }
                quote_uri = Some(u);
            }
        }
    }
    (has_media, quote_uri, is_creation_ref)
}
