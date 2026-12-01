//! 21-collection plugin indexer writing atomically into SQLite WAL with zero-underflow
//! materialized counters and notification synthesis (`BSKY-F11`).

use chrono::{TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use atproto_core::lexicon::app_bsky::actor::{ProfileRecord, StatusRecord};
use atproto_core::lexicon::app_bsky::embed::{EmbedMedia, RecordEmbed};
use atproto_core::lexicon::app_bsky::feed::{
    GeneratorRecord, LikeRecord, PostRecord, PostgateRecord, RepostRecord, ThreadgateRecord,
};
use atproto_core::lexicon::app_bsky::graph::{
    BlockRecord, FollowRecord, ListBlockRecord, ListItemRecord, ListRecord, StarterPackRecord,
    VerificationRecord,
};
use atproto_core::lexicon::app_bsky::labeler::LabelerServiceRecord;
use atproto_core::lexicon::app_bsky::notification::NotificationDeclarationRecord;
use atproto_core::lexicon::app_bsky::richtext::FacetFeature;
use atproto_core::lexicon::com_atproto::sync::JetstreamCommit;
use atproto_core::lexicon::fabushi_bot::{BotDeclaration, CreationItem};
use atproto_core::syntax::{AtUri, Datetime, Did};

use crate::error::AppViewResult;
use crate::labelers::extract_sanitized_self_label_vals;
use crate::search::{SearchActorDoc, SearchFeedGenDoc, SearchPostDoc, SearchStarterPackDoc};
use crate::store::{AppViewStore, ensure_actor_tx};

/// Search index synchronization action emitted by [`AppViewStore::index_collection_plugin`].
#[derive(Clone, Debug)]
pub enum SearchSyncAction {
    None,
    UpsertPost(SearchPostDoc),
    UpsertActor(SearchActorDoc),
    UpsertFeedGen(SearchFeedGenDoc),
    UpsertStarterPack(SearchStarterPackDoc),
    DeleteKey(String),
}

impl AppViewStore {
    /// Dispatches a Jetstream commit across all 21 ATProto & Fabushi collection plugins inside
    /// a single SQLite transaction, maintaining materialized counters without underflow.
    pub fn index_collection_plugin(
        &self,
        did: &Did,
        time_us: i64,
        commit: &JetstreamCommit,
    ) -> AppViewResult<SearchSyncAction> {
        let collection = commit.collection.as_str();
        let rkey = commit.rkey.as_str();
        let uri = format!("at://{did}/{collection}/{rkey}");
        let rev = commit.rev.as_str();
        let indexed_ms = (time_us / 1_000).max(0);
        let indexed_dt = Utc
            .timestamp_millis_opt(indexed_ms)
            .single()
            .unwrap_or_else(Utc::now);
        let indexed_iso = Datetime::from_utc(indexed_dt).to_string();

        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            ensure_actor_tx(&tx, did.as_str(), None, Some(rev), "handle.invalid", &indexed_iso)?;

            let action = if commit.operation == "delete" {
                delete_collection_tx(&tx, did.as_str(), collection, rkey, &uri, &indexed_iso, indexed_ms)?
            } else if let Some(record) = &commit.record {
                let cid_str = commit
                    .cid
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                upsert_collection_tx(
                    &tx,
                    did.as_str(),
                    collection,
                    rkey,
                    &uri,
                    &cid_str,
                    record,
                    &indexed_iso,
                    indexed_ms,
                )?
            } else {
                SearchSyncAction::None
            };

            tx.commit()?;
            Ok(action)
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_collection_tx(
    tx: &Connection,
    did: &str,
    collection: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<SearchSyncAction> {
    let record_json = serde_json::to_string(record)?;
    match collection {
        "app.bsky.feed.post" => {
            upsert_post_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)
        }
        "app.bsky.feed.repost" => {
            upsert_repost_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.like" => {
            upsert_like_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.generator" => {
            upsert_generator_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)
        }
        "app.bsky.feed.threadgate" => {
            upsert_threadgate_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.postgate" => {
            upsert_postgate_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.actor.profile" => {
            upsert_profile_tx(tx, did, record, indexed_iso)
        }
        "app.bsky.actor.status" => {
            if let Ok(rec) = serde_json::from_value::<StatusRecord>(record.clone()) {
                tx.execute(
                    "INSERT INTO actor_statuses (did, status, record_json, duration_minutes, created_at, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(did) DO UPDATE SET
                       status = excluded.status,
                       record_json = excluded.record_json,
                       duration_minutes = excluded.duration_minutes,
                       created_at = excluded.created_at,
                       indexed_at = excluded.indexed_at",
                    params![
                        did,
                        rec.status,
                        record_json,
                        rec.duration_minutes.map(i64::from),
                        rec.created_at.as_str(),
                        indexed_iso
                    ],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.follow" => {
            upsert_follow_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.block" => {
            if let Ok(rec) = serde_json::from_value::<BlockRecord>(record.clone()) {
                ensure_actor_tx(tx, rec.subject.as_str(), None, None, "handle.invalid", indexed_iso)?;
                tx.execute(
                    "INSERT INTO blocks (uri, cid, author_did, rkey, subject_did, created_at, indexed_at, indexed_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, subject_did = excluded.subject_did, indexed_at = excluded.indexed_at",
                    params![uri, cid, did, rkey, rec.subject.as_str(), rec.created_at.as_str(), indexed_iso, indexed_ms],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.list" => {
            upsert_list_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.listitem" => {
            upsert_list_item_tx(tx, did, rkey, uri, cid, record, indexed_iso, indexed_ms)?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.listblock" => {
            if let Ok(rec) = serde_json::from_value::<ListBlockRecord>(record.clone()) {
                tx.execute(
                    "INSERT INTO list_blocks (uri, cid, author_did, rkey, list_uri, created_at, indexed_at, indexed_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, list_uri = excluded.list_uri, indexed_at = excluded.indexed_at",
                    params![uri, cid, did, rkey, rec.subject.as_str(), rec.created_at.as_str(), indexed_iso, indexed_ms],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.starterpack" => {
            upsert_starter_pack_tx(tx, did, rkey, uri, cid, record, &record_json, indexed_iso, indexed_ms)
        }
        "app.bsky.graph.verification" => {
            if let Ok(rec) = serde_json::from_value::<VerificationRecord>(record.clone()) {
                ensure_actor_tx(tx, rec.subject.as_str(), None, None, "handle.invalid", indexed_iso)?;
                tx.execute(
                    "INSERT INTO verifications (uri, cid, issuer_did, rkey, subject_did, handle, display_name, created_at, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, handle = excluded.handle, display_name = excluded.display_name, indexed_at = excluded.indexed_at",
                    params![uri, cid, did, rkey, rec.subject.as_str(), rec.handle.as_str(), rec.display_name, rec.created_at.as_str(), indexed_iso],
                )?;
                insert_notification_tx(
                    tx,
                    rec.subject.as_str(),
                    uri,
                    cid,
                    did,
                    "verified",
                    None,
                    &record_json,
                    indexed_iso,
                    indexed_ms,
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.labeler.service" => {
            if let Ok(rec) = serde_json::from_value::<LabelerServiceRecord>(record.clone()) {
                let policies_json = serde_json::to_string(&rec.policies)?;
                let self_labels = extract_sanitized_self_label_vals(record);
                let self_labels_json = serde_json::to_string(&self_labels)?;
                let reason_types_json = rec.reason_types.as_ref().map(serde_json::to_string).transpose()?;
                let subject_types_json = rec.subject_types.as_ref().map(serde_json::to_string).transpose()?;
                let subject_collections_json = rec.subject_collections.as_ref().map(serde_json::to_string).transpose()?;
                tx.execute(
                    "INSERT INTO labeler_services (did, uri, cid, policies_json, self_labels_json, reason_types_json, subject_types_json, subject_collections_json, record_json, created_at, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(did) DO UPDATE SET
                       uri = excluded.uri, cid = excluded.cid, policies_json = excluded.policies_json,
                       self_labels_json = excluded.self_labels_json, reason_types_json = excluded.reason_types_json,
                       subject_types_json = excluded.subject_types_json, subject_collections_json = excluded.subject_collections_json,
                       record_json = excluded.record_json, indexed_at = excluded.indexed_at",
                    params![did, uri, cid, policies_json, self_labels_json, reason_types_json, subject_types_json, subject_collections_json, record_json, rec.created_at.as_str(), indexed_iso],
                )?;
                tx.execute("UPDATE actors SET is_labeler = 1 WHERE did = ?1", params![did])?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.notification.declaration" => {
            if let Ok(rec) = serde_json::from_value::<NotificationDeclarationRecord>(record.clone()) {
                tx.execute(
                    "UPDATE actors SET notif_allow_subscriptions = ?1 WHERE did = ?2",
                    params![rec.allow_subscriptions, did],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "chat.bsky.actor.declaration" => {
            let allow = record
                .get("allowIncoming")
                .and_then(|v| v.as_str())
                .unwrap_or("following");
            tx.execute(
                "UPDATE actors SET chat_allow_incoming = ?1 WHERE did = ?2",
                params![allow, did],
            )?;
            Ok(SearchSyncAction::None)
        }
        "app.fabushi.bot.declaration" => {
            if let Ok(rec) = serde_json::from_value::<BotDeclaration>(record.clone()) {
                tx.execute(
                    "INSERT INTO bot_declarations (did, uri, cid, record_json, created_at, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(did) DO UPDATE SET
                       uri = excluded.uri, cid = excluded.cid, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
                    params![did, uri, cid, record_json, rec.created_at.as_str(), indexed_iso],
                )?;
                tx.execute("UPDATE actors SET is_bot = 1 WHERE did = ?1", params![did])?;
                return load_actor_search_doc(tx, did).map(SearchSyncAction::UpsertActor);
            }
            Ok(SearchSyncAction::None)
        }
        "app.fabushi.creation.item" => {
            if let Ok(rec) = serde_json::from_value::<CreationItem>(record.clone()) {
                let kind_str = serde_json::to_string(&rec.kind)?.trim_matches('"').to_owned();
                let status_str = serde_json::to_string(&rec.review_status)?.trim_matches('"').to_owned();
                tx.execute(
                    "INSERT INTO creation_items (uri, cid, author_did, rkey, kind, title, review_status, record_json, created_at, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(uri) DO UPDATE SET
                       cid = excluded.cid, kind = excluded.kind, title = excluded.title,
                       review_status = excluded.review_status, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
                    params![uri, cid, did, rkey, kind_str, rec.title, status_str, record_json, rec.created_at.as_str(), indexed_iso],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.actor.link" => {
            tx.execute(
                "INSERT INTO actor_links (uri, did, rkey, cid, record_json, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
                params![uri, did, rkey, cid, record_json, indexed_iso],
            )?;
            Ok(SearchSyncAction::None)
        }
        _ => {
            tx.execute(
                "INSERT INTO extra_records (uri, collection, did, rkey, cid, record_json, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
                params![uri, collection, did, rkey, cid, record_json, indexed_iso],
            )?;
            Ok(SearchSyncAction::None)
        }
    }
}

fn delete_collection_tx(
    tx: &Connection,
    did: &str,
    collection: &str,
    _rkey: &str,
    uri: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<SearchSyncAction> {
    match collection {
        "app.bsky.feed.post" => {
            let existing: Option<(String, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT author_did, reply_parent_uri, quote_uri FROM posts WHERE uri = ?1",
                    params![uri],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((author_did, parent_uri, quote_uri)) = existing {
                tx.execute("DELETE FROM posts WHERE uri = ?1", params![uri])?;
                tx.execute(
                    "UPDATE actors SET posts_count = MAX(0, posts_count - 1) WHERE did = ?1",
                    params![author_did],
                )?;
                if let Some(p_uri) = parent_uri {
                    tx.execute(
                        "UPDATE posts SET reply_count = MAX(0, reply_count - 1) WHERE uri = ?1",
                        params![p_uri],
                    )?;
                }
                if let Some(q_uri) = quote_uri {
                    tx.execute(
                        "UPDATE posts SET quote_count = MAX(0, quote_count - 1) WHERE uri = ?1",
                        params![q_uri],
                    )?;
                }
                tx.execute("DELETE FROM notifications WHERE uri = ?1", params![uri])?;
            }
            Ok(SearchSyncAction::DeleteKey(uri.to_owned()))
        }
        "app.bsky.feed.repost" => {
            let subject: Option<String> = tx
                .query_row("SELECT subject_uri FROM reposts WHERE uri = ?1", params![uri], |r| r.get(0))
                .optional()?;
            if let Some(subj) = subject {
                tx.execute("DELETE FROM reposts WHERE uri = ?1", params![uri])?;
                tx.execute(
                    "UPDATE posts SET repost_count = MAX(0, repost_count - 1) WHERE uri = ?1",
                    params![subj],
                )?;
                tx.execute("DELETE FROM notifications WHERE uri = ?1", params![uri])?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.like" => {
            let subject: Option<String> = tx
                .query_row("SELECT subject_uri FROM likes WHERE uri = ?1", params![uri], |r| r.get(0))
                .optional()?;
            if let Some(subj) = subject {
                tx.execute("DELETE FROM likes WHERE uri = ?1", params![uri])?;
                tx.execute(
                    "UPDATE posts SET like_count = MAX(0, like_count - 1) WHERE uri = ?1",
                    params![subj],
                )?;
                tx.execute(
                    "UPDATE feed_generators SET like_count = MAX(0, like_count - 1) WHERE uri = ?1",
                    params![subj],
                )?;
                tx.execute(
                    "UPDATE labeler_services SET like_count = MAX(0, like_count - 1) WHERE uri = ?1",
                    params![subj],
                )?;
                tx.execute("DELETE FROM notifications WHERE uri = ?1", params![uri])?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.generator" => {
            let deleted = tx.execute("DELETE FROM feed_generators WHERE uri = ?1", params![uri])?;
            if deleted > 0 {
                tx.execute(
                    "UPDATE actors SET feedgens_count = MAX(0, feedgens_count - 1) WHERE did = ?1",
                    params![did],
                )?;
            }
            Ok(SearchSyncAction::DeleteKey(uri.to_owned()))
        }
        "app.bsky.feed.threadgate" => {
            tx.execute("DELETE FROM threadgates WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.feed.postgate" => {
            tx.execute("DELETE FROM postgates WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.actor.profile" => {
            tx.execute(
                "UPDATE actors SET display_name = NULL, description = NULL, pronouns = NULL, website = NULL,
                 avatar_cid = NULL, banner_cid = NULL, pinned_post_uri = NULL, pinned_post_cid = NULL,
                 self_labels_json = NULL WHERE did = ?1",
                params![did],
            )?;
            load_actor_search_doc(tx, did).map(SearchSyncAction::UpsertActor)
        }
        "app.bsky.actor.status" => {
            tx.execute("DELETE FROM actor_statuses WHERE did = ?1", params![did])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.follow" => {
            let existing: Option<(String, String, Option<String>)> = tx
                .query_row(
                    "SELECT author_did, subject_did, via_uri FROM follows WHERE uri = ?1",
                    params![uri],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((author, subject, via)) = existing {
                tx.execute("DELETE FROM follows WHERE uri = ?1", params![uri])?;
                tx.execute(
                    "UPDATE actors SET follows_count = MAX(0, follows_count - 1) WHERE did = ?1",
                    params![author],
                )?;
                tx.execute(
                    "UPDATE actors SET followers_count = MAX(0, followers_count - 1) WHERE did = ?1",
                    params![subject],
                )?;
                if let Some(via_uri) = via {
                    tx.execute(
                        "UPDATE starter_packs SET joined_all_time_count = MAX(0, joined_all_time_count - 1) WHERE uri = ?1",
                        params![via_uri],
                    )?;
                }
                tx.execute("DELETE FROM notifications WHERE uri = ?1", params![uri])?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.block" => {
            tx.execute("DELETE FROM blocks WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.list" => {
            let deleted = tx.execute("DELETE FROM lists WHERE uri = ?1", params![uri])?;
            if deleted > 0 {
                tx.execute(
                    "UPDATE actors SET lists_count = MAX(0, lists_count - 1) WHERE did = ?1",
                    params![did],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.listitem" => {
            let list_uri: Option<String> = tx
                .query_row("SELECT list_uri FROM list_items WHERE uri = ?1", params![uri], |r| r.get(0))
                .optional()?;
            if let Some(lu) = list_uri {
                tx.execute("DELETE FROM list_items WHERE uri = ?1", params![uri])?;
                tx.execute(
                    "UPDATE lists SET list_item_count = MAX(0, list_item_count - 1) WHERE uri = ?1",
                    params![lu],
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.listblock" => {
            tx.execute("DELETE FROM list_blocks WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.graph.starterpack" => {
            let deleted = tx.execute("DELETE FROM starter_packs WHERE uri = ?1", params![uri])?;
            if deleted > 0 {
                tx.execute(
                    "UPDATE actors SET starter_packs_count = MAX(0, starter_packs_count - 1) WHERE did = ?1",
                    params![did],
                )?;
            }
            Ok(SearchSyncAction::DeleteKey(uri.to_owned()))
        }
        "app.bsky.graph.verification" => {
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT subject_did, cid FROM verifications WHERE uri = ?1",
                    params![uri],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((subject, prev_cid)) = existing {
                tx.execute("DELETE FROM verifications WHERE uri = ?1", params![uri])?;
                insert_notification_tx(
                    tx,
                    &subject,
                    uri,
                    &prev_cid,
                    did,
                    "unverified",
                    None,
                    "{}",
                    indexed_iso,
                    indexed_ms,
                )?;
            }
            Ok(SearchSyncAction::None)
        }
        "app.bsky.labeler.service" => {
            tx.execute("DELETE FROM labeler_services WHERE did = ?1 OR uri = ?2", params![did, uri])?;
            tx.execute("UPDATE actors SET is_labeler = 0 WHERE did = ?1", params![did])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.notification.declaration" => {
            tx.execute("UPDATE actors SET notif_allow_subscriptions = NULL WHERE did = ?1", params![did])?;
            Ok(SearchSyncAction::None)
        }
        "chat.bsky.actor.declaration" => {
            tx.execute("UPDATE actors SET chat_allow_incoming = NULL WHERE did = ?1", params![did])?;
            Ok(SearchSyncAction::None)
        }
        "app.fabushi.bot.declaration" => {
            tx.execute("DELETE FROM bot_declarations WHERE did = ?1 OR uri = ?2", params![did, uri])?;
            tx.execute("UPDATE actors SET is_bot = 0 WHERE did = ?1", params![did])?;
            load_actor_search_doc(tx, did).map(SearchSyncAction::UpsertActor)
        }
        "app.fabushi.creation.item" => {
            tx.execute("DELETE FROM creation_items WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        "app.bsky.actor.link" => {
            tx.execute("DELETE FROM actor_links WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
        _ => {
            tx.execute("DELETE FROM extra_records WHERE uri = ?1", params![uri])?;
            Ok(SearchSyncAction::None)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_post_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<SearchSyncAction> {
    let Ok(post) = serde_json::from_value::<PostRecord>(record.clone()) else {
        return Ok(SearchSyncAction::None);
    };
    let created_iso = post.created_at.as_str().to_owned();
    let created_ms = post.created_at.to_utc_chrono().timestamp_millis();

    let (reply_root_uri, reply_root_cid, reply_parent_uri, reply_parent_cid) =
        if let Some(reply) = &post.reply {
            (
                Some(reply.root.uri.to_string()),
                Some(reply.root.cid.to_string()),
                Some(reply.parent.uri.to_string()),
                Some(reply.parent.cid.to_string()),
            )
        } else {
            (None, None, None, None)
        };

    let (quote_uri, quote_cid, has_media, has_video, mut domains, mut urls) =
        extract_embed_metadata(post.embed.as_ref());

    let mut tags: Vec<String> = post.tags.clone().unwrap_or_default();
    let mut mentions: Vec<String> = Vec::new();
    if let Some(facets) = &post.facets {
        for facet in facets {
            for feat in &facet.features {
                match feat {
                    FacetFeature::Mention { did: m_did } => {
                        let s = m_did.to_string();
                        if !mentions.contains(&s) {
                            mentions.push(s);
                        }
                    }
                    FacetFeature::Tag { tag } => {
                        if !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                            tags.push(tag.clone());
                        }
                    }
                    FacetFeature::Link { uri: link_uri } => {
                        urls.push(link_uri.clone());
                        if let Ok(parsed) = url::Url::parse(link_uri)
                            && let Some(host) = parsed.host_str()
                        {
                            domains.push(host.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }
    let langs: Vec<String> = post
        .langs
        .as_ref()
        .map(|ls| ls.iter().map(|l| l.as_str().to_owned()).collect())
        .unwrap_or_default();
    let self_labels = extract_sanitized_self_label_vals(record);

    let prev: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT reply_parent_uri, quote_uri FROM posts WHERE uri = ?1",
            params![uri],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    tx.execute(
        "INSERT INTO posts (
           uri, cid, author_did, rkey, text, record_json,
           reply_root_uri, reply_root_cid, reply_parent_uri, reply_parent_cid,
           quote_uri, quote_cid, has_media, has_video,
           langs_json, tags_json, mentions_json, self_labels_json,
           created_at, created_at_ms, indexed_at, indexed_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
         ON CONFLICT(uri) DO UPDATE SET
           cid = excluded.cid, text = excluded.text, record_json = excluded.record_json,
           reply_root_uri = excluded.reply_root_uri, reply_root_cid = excluded.reply_root_cid,
           reply_parent_uri = excluded.reply_parent_uri, reply_parent_cid = excluded.reply_parent_cid,
           quote_uri = excluded.quote_uri, quote_cid = excluded.quote_cid,
           has_media = excluded.has_media, has_video = excluded.has_video,
           langs_json = excluded.langs_json, tags_json = excluded.tags_json,
           mentions_json = excluded.mentions_json, self_labels_json = excluded.self_labels_json,
           indexed_at = excluded.indexed_at, indexed_at_ms = excluded.indexed_at_ms",
        params![
            uri,
            cid,
            did,
            rkey,
            post.text,
            record_json,
            reply_root_uri,
            reply_root_cid,
            reply_parent_uri,
            reply_parent_cid,
            quote_uri,
            quote_cid,
            i64::from(has_media),
            i64::from(has_video),
            serde_json::to_string(&langs)?,
            serde_json::to_string(&tags)?,
            serde_json::to_string(&mentions)?,
            serde_json::to_string(&self_labels)?,
            created_iso,
            created_ms,
            indexed_iso,
            indexed_ms
        ],
    )?;

    if prev.is_none() {
        tx.execute(
            "UPDATE actors SET posts_count = posts_count + 1 WHERE did = ?1",
            params![did],
        )?;
        if let Some(ref p_uri) = reply_parent_uri {
            tx.execute(
                "UPDATE posts SET reply_count = reply_count + 1 WHERE uri = ?1",
                params![p_uri],
            )?;
            if let Some(parent_author) = extract_did_from_at_uri(p_uri)
                && parent_author != did
            {
                insert_notification_tx(
                    tx,
                    &parent_author,
                    uri,
                    cid,
                    did,
                    "reply",
                    Some(p_uri),
                    record_json,
                    indexed_iso,
                    indexed_ms,
                )?;
            }
        }
        if let Some(ref q_uri) = quote_uri {
            tx.execute(
                "UPDATE posts SET quote_count = quote_count + 1 WHERE uri = ?1",
                params![q_uri],
            )?;
            if let Some(quoted_author) = extract_did_from_at_uri(q_uri)
                && quoted_author != did
            {
                insert_notification_tx(
                    tx,
                    &quoted_author,
                    uri,
                    cid,
                    did,
                    "quote",
                    Some(q_uri),
                    record_json,
                    indexed_iso,
                    indexed_ms,
                )?;
            }
        }
        for m_did in &mentions {
            if m_did != did {
                insert_notification_tx(
                    tx,
                    m_did,
                    uri,
                    cid,
                    did,
                    "mention",
                    None,
                    record_json,
                    indexed_iso,
                    indexed_ms,
                )?;
            }
        }
    }

    let (handle, is_bot): (String, bool) = tx
        .query_row(
            "SELECT handle, is_bot FROM actors WHERE did = ?1",
            params![did],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?
        .unwrap_or_else(|| ("handle.invalid".to_owned(), false));

    let engagement: i64 = tx
        .query_row(
            "SELECT like_count + repost_count * 2 + reply_count + quote_count * 2 FROM posts WHERE uri = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);

    Ok(SearchSyncAction::UpsertPost(SearchPostDoc {
        uri: uri.to_owned(),
        author_did: did.to_owned(),
        author_handle: handle,
        text: post.text,
        tags,
        langs,
        mentions,
        domains,
        urls,
        has_media,
        is_bot,
        created_at_ms: created_ms,
        engagement,
    }))
}

#[allow(clippy::too_many_arguments)]
fn upsert_repost_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<RepostRecord>(record.clone()) else {
        return Ok(());
    };
    let existed: Option<String> = tx
        .query_row("SELECT subject_uri FROM reposts WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let subject_uri = rec.subject.uri.to_string();
    let via_uri = rec.via.as_ref().map(|v| v.uri.to_string());
    let via_cid = rec.via.as_ref().map(|v| v.cid.to_string());

    tx.execute(
        "INSERT INTO reposts (uri, cid, author_did, rkey, subject_uri, subject_cid, via_uri, via_cid, created_at, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, subject_uri = excluded.subject_uri, subject_cid = excluded.subject_cid",
        params![uri, cid, did, rkey, subject_uri, rec.subject.cid.to_string(), via_uri, via_cid, rec.created_at.as_str(), indexed_iso, indexed_ms],
    )?;

    if existed.is_none() {
        tx.execute(
            "UPDATE posts SET repost_count = repost_count + 1 WHERE uri = ?1",
            params![subject_uri],
        )?;
        let reason = if via_uri.is_some() { "repost-via-repost" } else { "repost" };
        if let Some(subj_author) = extract_did_from_at_uri(&subject_uri)
            && subj_author != did
        {
            insert_notification_tx(
                tx,
                &subj_author,
                uri,
                cid,
                did,
                reason,
                Some(&subject_uri),
                record_json,
                indexed_iso,
                indexed_ms,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_like_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<LikeRecord>(record.clone()) else {
        return Ok(());
    };
    let existed: Option<String> = tx
        .query_row("SELECT subject_uri FROM likes WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let subject_uri = rec.subject.uri.to_string();
    let via_uri = rec.via.as_ref().map(|v| v.uri.to_string());
    let via_cid = rec.via.as_ref().map(|v| v.cid.to_string());

    tx.execute(
        "INSERT INTO likes (uri, cid, author_did, rkey, subject_uri, subject_cid, via_uri, via_cid, created_at, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, subject_uri = excluded.subject_uri, subject_cid = excluded.subject_cid",
        params![uri, cid, did, rkey, subject_uri, rec.subject.cid.to_string(), via_uri, via_cid, rec.created_at.as_str(), indexed_iso, indexed_ms],
    )?;

    if existed.is_none() {
        tx.execute(
            "UPDATE posts SET like_count = like_count + 1 WHERE uri = ?1",
            params![subject_uri],
        )?;
        tx.execute(
            "UPDATE feed_generators SET like_count = like_count + 1 WHERE uri = ?1",
            params![subject_uri],
        )?;
        tx.execute(
            "UPDATE labeler_services SET like_count = like_count + 1 WHERE uri = ?1",
            params![subject_uri],
        )?;
        let reason = if via_uri.is_some() { "like-via-repost" } else { "like" };
        if let Some(subj_author) = extract_did_from_at_uri(&subject_uri)
            && subj_author != did
        {
            insert_notification_tx(
                tx,
                &subj_author,
                uri,
                cid,
                did,
                reason,
                Some(&subject_uri),
                record_json,
                indexed_iso,
                indexed_ms,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_generator_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<SearchSyncAction> {
    let Ok(rec) = serde_json::from_value::<GeneratorRecord>(record.clone()) else {
        return Ok(SearchSyncAction::None);
    };
    let existed: Option<i64> = tx
        .query_row("SELECT 1 FROM feed_generators WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let avatar_cid = rec.avatar.as_ref().map(|b| b.ref_cid.to_string());
    let facets_json = rec.description_facets.as_ref().map(serde_json::to_string).transpose()?;
    let self_labels = extract_sanitized_self_label_vals(record);
    tx.execute(
        "INSERT INTO feed_generators (
           uri, cid, creator_did, rkey, service_did, display_name, description, description_facets_json,
           avatar_cid, accepts_interactions, content_mode, self_labels_json, record_json, created_at, indexed_at, indexed_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(uri) DO UPDATE SET
           cid = excluded.cid, service_did = excluded.service_did, display_name = excluded.display_name,
           description = excluded.description, description_facets_json = excluded.description_facets_json,
           avatar_cid = excluded.avatar_cid, accepts_interactions = excluded.accepts_interactions,
           content_mode = excluded.content_mode, self_labels_json = excluded.self_labels_json,
           record_json = excluded.record_json, indexed_at = excluded.indexed_at",
        params![
            uri,
            cid,
            did,
            rkey,
            rec.did.as_str(),
            rec.display_name,
            rec.description,
            facets_json,
            avatar_cid,
            i64::from(rec.accepts_interactions.unwrap_or(false)),
            rec.content_mode,
            serde_json::to_string(&self_labels)?,
            record_json,
            rec.created_at.as_str(),
            indexed_iso,
            indexed_ms
        ],
    )?;
    if existed.is_none() {
        tx.execute(
            "UPDATE actors SET feedgens_count = feedgens_count + 1 WHERE did = ?1",
            params![did],
        )?;
    }
    Ok(SearchSyncAction::UpsertFeedGen(SearchFeedGenDoc {
        uri: uri.to_owned(),
        creator_did: did.to_owned(),
        display_name: rec.display_name,
        description: rec.description.unwrap_or_default(),
        like_count: 0,
    }))
}

#[allow(clippy::too_many_arguments)]
fn upsert_threadgate_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<ThreadgateRecord>(record.clone()) else {
        return Ok(());
    };
    // Strictly enforce rkey-binding: at://{did}/app.bsky.feed.threadgate/{rkey} MUST target
    // at://{did}/app.bsky.feed.post/{rkey}. Mismatched rkey or author MUST be ignored!
    let expected_post_uri = format!("at://{did}/app.bsky.feed.post/{rkey}");
    if rec.post.as_str() != expected_post_uri {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO threadgates (post_uri, uri, cid, author_did, rkey, record_json, created_at, indexed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(post_uri) DO UPDATE SET
           uri = excluded.uri, cid = excluded.cid, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
        params![expected_post_uri, uri, cid, did, rkey, record_json, rec.created_at.as_str(), indexed_iso],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_postgate_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<PostgateRecord>(record.clone()) else {
        return Ok(());
    };
    // Strictly enforce rkey-binding: at://{did}/app.bsky.feed.postgate/{rkey} -> post/{rkey}.
    let expected_post_uri = format!("at://{did}/app.bsky.feed.post/{rkey}");
    if rec.post.as_str() != expected_post_uri {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO postgates (post_uri, uri, cid, author_did, rkey, record_json, created_at, indexed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(post_uri) DO UPDATE SET
           uri = excluded.uri, cid = excluded.cid, record_json = excluded.record_json, indexed_at = excluded.indexed_at",
        params![expected_post_uri, uri, cid, did, rkey, record_json, rec.created_at.as_str(), indexed_iso],
    )?;
    Ok(())
}

fn upsert_profile_tx(
    tx: &Connection,
    did: &str,
    record: &serde_json::Value,
    indexed_iso: &str,
) -> AppViewResult<SearchSyncAction> {
    let Ok(prof) = serde_json::from_value::<ProfileRecord>(record.clone()) else {
        return Ok(SearchSyncAction::None);
    };
    let avatar_cid = prof.avatar.as_ref().map(|b| b.ref_cid.to_string());
    let banner_cid = prof.banner.as_ref().map(|b| b.ref_cid.to_string());
    let pinned_uri = prof.pinned_post.as_ref().map(|s| s.uri.to_string());
    let pinned_cid = prof.pinned_post.as_ref().map(|s| s.cid.to_string());
    let joined_sp_uri = prof.joined_via_starter_pack.as_ref().map(|s| s.uri.to_string());
    let joined_sp_cid = prof.joined_via_starter_pack.as_ref().map(|s| s.cid.to_string());
    let self_labels = extract_sanitized_self_label_vals(record);
    let has_bot_self_label = self_labels.iter().any(|v| v == "bot");
    let created_at = prof.created_at.as_ref().map(|d| d.as_str().to_owned());

    tx.execute(
        "UPDATE actors SET
           display_name = ?1, description = ?2, pronouns = ?3, website = ?4,
           avatar_cid = ?5, banner_cid = ?6,
           pinned_post_uri = ?7, pinned_post_cid = ?8,
           joined_via_starter_pack_uri = ?9, joined_via_starter_pack_cid = ?10,
           self_labels_json = ?11, profile_created_at = COALESCE(?12, profile_created_at),
           profile_indexed_at = ?13,
           is_bot = CASE WHEN ?14 = 1 THEN 1 ELSE is_bot END
         WHERE did = ?15",
        params![
            prof.display_name,
            prof.description,
            prof.pronouns,
            prof.website,
            avatar_cid,
            banner_cid,
            pinned_uri,
            pinned_cid,
            joined_sp_uri,
            joined_sp_cid,
            serde_json::to_string(&self_labels)?,
            created_at,
            indexed_iso,
            i64::from(has_bot_self_label),
            did
        ],
    )?;

    load_actor_search_doc(tx, did).map(SearchSyncAction::UpsertActor)
}

#[allow(clippy::too_many_arguments)]
fn upsert_follow_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<FollowRecord>(record.clone()) else {
        return Ok(());
    };
    let subject = rec.subject.as_str();
    ensure_actor_tx(tx, subject, None, None, "handle.invalid", indexed_iso)?;
    let existed: Option<String> = tx
        .query_row("SELECT subject_did FROM follows WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let via_uri = rec.via.as_ref().map(|v| v.uri.to_string());
    let via_cid = rec.via.as_ref().map(|v| v.cid.to_string());
    tx.execute(
        "INSERT INTO follows (uri, cid, author_did, rkey, subject_did, via_uri, via_cid, created_at, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, subject_did = excluded.subject_did",
        params![uri, cid, did, rkey, subject, via_uri, via_cid, rec.created_at.as_str(), indexed_iso, indexed_ms],
    )?;
    if existed.is_none() {
        tx.execute(
            "UPDATE actors SET follows_count = follows_count + 1 WHERE did = ?1",
            params![did],
        )?;
        tx.execute(
            "UPDATE actors SET followers_count = followers_count + 1 WHERE did = ?1",
            params![subject],
        )?;
        if subject != did {
            insert_notification_tx(
                tx,
                subject,
                uri,
                cid,
                did,
                "follow",
                None,
                record_json,
                indexed_iso,
                indexed_ms,
            )?;
        }
        if let Some(ref sp_uri) = via_uri
            && sp_uri.contains("/app.bsky.graph.starterpack/")
        {
            tx.execute(
                "UPDATE starter_packs SET joined_all_time_count = joined_all_time_count + 1 WHERE uri = ?1",
                params![sp_uri],
            )?;
            if let Some(sp_creator) = extract_did_from_at_uri(sp_uri)
                && sp_creator != did
            {
                insert_notification_tx(
                    tx,
                    &sp_creator,
                    uri,
                    cid,
                    did,
                    "starterpack-joined",
                    Some(sp_uri),
                    record_json,
                    indexed_iso,
                    indexed_ms,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_list_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<ListRecord>(record.clone()) else {
        return Ok(());
    };
    let existed: Option<i64> = tx
        .query_row("SELECT 1 FROM lists WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let purpose = serde_json::to_string(&rec.purpose)?.trim_matches('"').to_owned();
    let avatar_cid = rec.avatar.as_ref().map(|b| b.ref_cid.to_string());
    let facets_json = rec.description_facets.as_ref().map(serde_json::to_string).transpose()?;
    let self_labels = extract_sanitized_self_label_vals(record);
    tx.execute(
        "INSERT INTO lists (
           uri, cid, creator_did, rkey, purpose, name, description, description_facets_json,
           avatar_cid, self_labels_json, record_json, created_at, indexed_at, indexed_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(uri) DO UPDATE SET
           cid = excluded.cid, purpose = excluded.purpose, name = excluded.name,
           description = excluded.description, description_facets_json = excluded.description_facets_json,
           avatar_cid = excluded.avatar_cid, self_labels_json = excluded.self_labels_json,
           record_json = excluded.record_json, indexed_at = excluded.indexed_at",
        params![
            uri,
            cid,
            did,
            rkey,
            purpose,
            rec.name,
            rec.description,
            facets_json,
            avatar_cid,
            serde_json::to_string(&self_labels)?,
            record_json,
            rec.created_at.as_str(),
            indexed_iso,
            indexed_ms
        ],
    )?;
    if existed.is_none() {
        tx.execute(
            "UPDATE actors SET lists_count = lists_count + 1 WHERE did = ?1",
            params![did],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_list_item_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    let Ok(rec) = serde_json::from_value::<ListItemRecord>(record.clone()) else {
        return Ok(());
    };
    ensure_actor_tx(tx, rec.subject.as_str(), None, None, "handle.invalid", indexed_iso)?;
    let existed: Option<i64> = tx
        .query_row("SELECT 1 FROM list_items WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    tx.execute(
        "INSERT INTO list_items (uri, cid, creator_did, rkey, list_uri, subject_did, created_at, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(uri) DO UPDATE SET cid = excluded.cid, list_uri = excluded.list_uri, subject_did = excluded.subject_did",
        params![uri, cid, did, rkey, rec.list.as_str(), rec.subject.as_str(), rec.created_at.as_str(), indexed_iso, indexed_ms],
    )?;
    if existed.is_none() {
        tx.execute(
            "UPDATE lists SET list_item_count = list_item_count + 1 WHERE uri = ?1",
            params![rec.list.as_str()],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_starter_pack_tx(
    tx: &Connection,
    did: &str,
    rkey: &str,
    uri: &str,
    cid: &str,
    record: &serde_json::Value,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<SearchSyncAction> {
    let Ok(rec) = serde_json::from_value::<StarterPackRecord>(record.clone()) else {
        return Ok(SearchSyncAction::None);
    };
    let existed: Option<i64> = tx
        .query_row("SELECT 1 FROM starter_packs WHERE uri = ?1", params![uri], |r| r.get(0))
        .optional()?;
    let feeds_json = rec.feeds.as_ref().map(serde_json::to_string).transpose()?;
    let created_ms = rec.created_at.to_utc_chrono().timestamp_millis();
    tx.execute(
        "INSERT INTO starter_packs (uri, cid, creator_did, rkey, name, description, list_uri, feeds_json, record_json, created_at, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(uri) DO UPDATE SET
           cid = excluded.cid, name = excluded.name, description = excluded.description,
           list_uri = excluded.list_uri, feeds_json = excluded.feeds_json,
           record_json = excluded.record_json, indexed_at = excluded.indexed_at",
        params![uri, cid, did, rkey, rec.name, rec.description, rec.list.as_str(), feeds_json, record_json, rec.created_at.as_str(), indexed_iso, indexed_ms],
    )?;
    if existed.is_none() {
        tx.execute(
            "UPDATE actors SET starter_packs_count = starter_packs_count + 1 WHERE did = ?1",
            params![did],
        )?;
    }
    Ok(SearchSyncAction::UpsertStarterPack(SearchStarterPackDoc {
        uri: uri.to_owned(),
        creator_did: did.to_owned(),
        name: rec.name,
        description: rec.description.unwrap_or_default(),
        created_at_ms: created_ms,
    }))
}

#[allow(clippy::too_many_arguments)]
fn insert_notification_tx(
    tx: &Connection,
    recipient_did: &str,
    uri: &str,
    cid: &str,
    author_did: &str,
    reason: &str,
    reason_subject: Option<&str>,
    record_json: &str,
    indexed_iso: &str,
    indexed_ms: i64,
) -> AppViewResult<()> {
    tx.execute(
        "INSERT INTO notifications (recipient_did, uri, cid, author_did, reason, reason_subject, record_json, indexed_at, indexed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(recipient_did, uri, reason) DO UPDATE SET
           cid = excluded.cid, reason_subject = excluded.reason_subject, record_json = excluded.record_json",
        params![recipient_did, uri, cid, author_did, reason, reason_subject, record_json, indexed_iso, indexed_ms],
    )?;
    Ok(())
}

fn load_actor_search_doc(tx: &Connection, did: &str) -> AppViewResult<SearchActorDoc> {
    let (handle, display_name, description, is_bot, followers_count): (
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
    ) = tx.query_row(
        "SELECT handle, display_name, description, is_bot, followers_count FROM actors WHERE did = ?1",
        params![did],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    Ok(SearchActorDoc {
        did: did.to_owned(),
        handle,
        display_name: display_name.unwrap_or_default(),
        description: description.unwrap_or_default(),
        is_bot: is_bot != 0,
        followers_count,
    })
}

fn extract_embed_metadata(
    embed: Option<&RecordEmbed>,
) -> (Option<String>, Option<String>, bool, bool, Vec<String>, Vec<String>) {
    let mut quote_uri = None;
    let mut quote_cid = None;
    let mut has_media = false;
    let mut has_video = false;
    let mut domains = Vec::new();
    let mut urls = Vec::new();

    if let Some(emb) = embed {
        match emb {
            RecordEmbed::Images(_) | RecordEmbed::Gallery(_) => {
                has_media = true;
            }
            RecordEmbed::Video(_) => {
                has_media = true;
                has_video = true;
            }
            RecordEmbed::External(ext) => {
                urls.push(ext.external.uri.clone());
                if let Ok(u) = url::Url::parse(&ext.external.uri)
                    && let Some(h) = u.host_str()
                {
                    domains.push(h.to_ascii_lowercase());
                }
            }
            RecordEmbed::Record(rec) => {
                quote_uri = Some(rec.record.uri.to_string());
                quote_cid = Some(rec.record.cid.to_string());
            }
            RecordEmbed::RecordWithMedia(rwm) => {
                quote_uri = Some(rwm.record.record.uri.to_string());
                quote_cid = Some(rwm.record.record.cid.to_string());
                match &rwm.media {
                    EmbedMedia::Images(_) | EmbedMedia::Gallery(_) => has_media = true,
                    EmbedMedia::Video(_) => {
                        has_media = true;
                        has_video = true;
                    }
                    EmbedMedia::External(ext) => {
                        urls.push(ext.external.uri.clone());
                        if let Ok(u) = url::Url::parse(&ext.external.uri)
                            && let Some(h) = u.host_str()
                        {
                            domains.push(h.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }
    (quote_uri, quote_cid, has_media, has_video, domains, urls)
}

fn extract_did_from_at_uri(uri: &str) -> Option<String> {
    AtUri::parse(uri)
        .ok()
        .and_then(|u| u.authority().as_did().map(ToString::to_string))
}
