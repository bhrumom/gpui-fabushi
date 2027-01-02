//! Bidirectional zero-split-brain ATProto <-> Legacy Community projector, write-through
//! sync helpers, Ozone moderation bridge, and non-breaking JSON enrichment (`BSKY-F19`).

use std::str::FromStr;
use std::sync::{Arc, Weak};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::ProfileRecord;
use atproto_core::lexicon::app_bsky::bookmark::{CreateBookmarkInput, DeleteBookmarkInput};
use atproto_core::lexicon::app_bsky::embed::{EmbedRecord, RecordEmbed};
use atproto_core::lexicon::app_bsky::feed::{LikeRecord, PostRecord, ReplyRef, RepostRecord};
use atproto_core::lexicon::app_bsky::graph::{BlockRecord, FollowRecord};
use atproto_core::lexicon::app_bsky::richtext::{ByteSlice, Facet, FacetFeature};
use atproto_core::lexicon::com_atproto::label::RecordLabels;
use atproto_core::lexicon::com_atproto::moderation::{
    CreateReportInput, ModerationReasonType, ReportSubject,
};
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::com_atproto::sync::{JetstreamEvent, JetstreamEventKind};
use atproto_core::lexicon::fabushi_bot::{
    BOT_DECLARATION_COLLECTION, BotActorKind, BotDeclaration,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventAcknowledge, ModEventReverseTakedown, ModEventTakedown,
    ModTool, OzoneSubject,
};
use atproto_core::lexicon::tools_ozone::team::TeamRole;
use atproto_core::richtext::extract_facets_with_resolver;
use atproto_core::syntax::{AtIdentifier, AtUri, Datetime, Did, Nsid, RecordKey};
use bsky_appview::types::MuteActorInput;
use bsky_ozone::OzoneCaller;
use chrono::Utc;
use fabushi_community::atproto_compat::{
    extract_atproto_mention_spans, normalize_atproto_rkey_from_id,
};
use fabushi_community::model::extract_entities;
use fabushi_community::store::ops;
use fabushi_core::error::TelegramError;
use fabushi_proto::community_contracts::{
    ActorKind, CommunityActorDto, CommunityCommentDto, CommunityPostDto, ModActionKind, PostStatus,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::identity::{
    clamp_text_limits, ensure_actor_atproto_identity, map_atproto_autonomy_to_legacy,
};
use crate::db::{AtprotoActorLinkRow, AtprotoRecordLinkRow, ServerDatabase};
use crate::routes::community::{
    broadcast_community_event, delete_post_in_search, sync_post_in_search,
};
use crate::server::AppState;

/// Registers the ATProto -> Legacy Community projector callback ONCE per `AppState`,
/// capturing ONLY `Weak<AppState>` (never `Arc<AppState>`).
pub fn register_legacy_jetstream_projector(state: &Arc<AppState>) {
    if !state.atproto.try_register_legacy_projector() {
        return;
    }
    let weak_state: Weak<AppState> = Arc::downgrade(state);
    state
        .atproto
        .register_jetstream_projector(Arc::new(move |ev: &JetstreamEvent| {
            let Some(st) = weak_state.upgrade() else {
                return;
            };
            if st.gateway_hub.is_shutdown() {
                return;
            }
            project_jetstream_event_to_legacy(&st, ev);
        }));
}

fn short_hash_hex(input: &str, bytes: usize) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(bytes * 2);
    for b in &digest[..bytes.min(digest.len())] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn derive_legacy_handle_from_atproto(handle_opt: Option<&str>, did: &str) -> String {
    let raw = handle_opt
        .and_then(|h| h.split('.').next())
        .unwrap_or_default();
    let mut cleaned: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while cleaned.contains("__") {
        cleaned = cleaned.replace("__", "_");
    }
    let cleaned = cleaned.trim_matches('_').to_owned();
    if cleaned.len() >= 2 && cleaned.len() <= 32 {
        cleaned
    } else {
        format!("atp_{}", short_hash_hex(did, 6))
    }
}

/// Ensures a `community_actors` row and `atproto_actor_links` row exist for `did`,
/// returning `(actor_id, is_bot_like)`.
fn ensure_legacy_actor_for_did(
    state: &AppState,
    did: &Did,
    hint_handle: Option<&str>,
    now_ms: i64,
) -> Option<(String, bool)> {
    if let Ok(Some(link)) = state.db.get_atproto_actor_link_by_did(did.as_str()) {
        let is_bot = link.actor_kind != "human";
        let _ = state.db.pool().with_transaction(|tx| {
            ensure_actor_row_exists_tx(
                tx,
                &link.actor_id,
                &link.atproto_handle,
                did.as_str(),
                &link.actor_kind,
                link.user_id,
                link.owner_user_id,
                now_ms,
            )
        });
        return Some((link.actor_id, is_bot));
    }

    let handle_str = hint_handle
        .map(ToOwned::to_owned)
        .or_else(|| {
            state
                .atproto
                .pds
                .store()
                .get_account_by_did(did)
                .ok()
                .flatten()
                .map(|a| a.handle.normalized_str())
        })
        .or_else(|| {
            state
                .atproto
                .appview
                .store()
                .get_actor(did.as_str())
                .ok()
                .flatten()
                .map(|a| a.handle)
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| {
            format!(
                "atp-{}.{}",
                short_hash_hex(did.as_str(), 5),
                state.atproto.pds_hostname
            )
        });

    let actor_id = did.as_str().to_owned();
    let link = AtprotoActorLinkRow {
        actor_id: actor_id.clone(),
        did: did.as_str().to_owned(),
        atproto_handle: handle_str.clone(),
        user_id: None,
        owner_user_id: None,
        owner_did: None,
        actor_kind: "human".to_owned(),
        signing_key_multikey: String::new(),
        declaration_uri: None,
        profile_uri: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    let _ = state.db.upsert_atproto_actor_link(&link);
    let _ = state.db.pool().with_transaction(|tx| {
        ensure_actor_row_exists_tx(
            tx,
            &actor_id,
            &handle_str,
            did.as_str(),
            "human",
            None,
            None,
            now_ms,
        )
    });
    Some((actor_id, false))
}

#[allow(clippy::too_many_arguments)]
fn ensure_actor_row_exists_tx(
    tx: &Connection,
    actor_id: &str,
    atproto_handle: &str,
    did: &str,
    actor_kind: &str,
    linked_user_id: Option<i64>,
    owner_user_id: Option<i64>,
    now_ms: i64,
) -> Result<(), TelegramError> {
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM community_actors WHERE actor_id = ?1)",
            params![actor_id],
            |r| r.get(0),
        )
        .map_err(|e| TelegramError::Database(e.to_string()))?;
    if exists {
        if linked_user_id.is_some() || owner_user_id.is_some() {
            let _ = tx.execute(
                "UPDATE community_actors
                 SET linked_user_id = COALESCE(linked_user_id, ?2),
                     owner_user_id = COALESCE(owner_user_id, ?3)
                 WHERE actor_id = ?1",
                params![actor_id, linked_user_id, owner_user_id],
            );
        }
        return Ok(());
    }
    let mut handle = derive_legacy_handle_from_atproto(Some(atproto_handle), did);
    let taken: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM community_actors WHERE handle = ?1 COLLATE NOCASE)",
            params![&handle],
            |r| r.get(0),
        )
        .map_err(|e| TelegramError::Database(e.to_string()))?;
    if taken {
        handle = format!("atp_{}", short_hash_hex(did, 6));
    }
    let display_name = handle.clone();
    let kind_norm = match actor_kind {
        "bot" | "hybrid_agent" => actor_kind,
        _ => "human",
    };
    tx.execute(
        "INSERT OR IGNORE INTO community_actors (
            actor_id, linked_user_id, owner_user_id, actor_kind, handle, display_name, bio,
            avatar_shape, avatar_color, verified_tier,
            bot_capabilities_json, bot_autonomy_mode, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', 'classic', 'blue', 'none', '[]', 'manual', ?7, ?7)",
        params![
            actor_id,
            linked_user_id,
            owner_user_id,
            kind_norm,
            handle,
            display_name,
            now_ms
        ],
    )
    .map_err(|e| TelegramError::Database(e.to_string()))?;
    Ok(())
}

fn project_jetstream_event_to_legacy(state: &AppState, ev: &JetstreamEvent) {
    let now_ms = (ev.time_us / 1_000).max(Utc::now().timestamp_millis());
    match ev.kind {
        JetstreamEventKind::Identity => {
            let hint = ev
                .identity
                .as_ref()
                .and_then(|id| id.handle.as_ref())
                .map(|h| h.normalized_str());
            if let Some(ref handle) = hint
                && let Ok(Some(mut link)) = state.db.get_atproto_actor_link_by_did(ev.did.as_str())
                && !link.atproto_handle.eq_ignore_ascii_case(handle)
            {
                link.atproto_handle = handle.clone();
                link.updated_at_ms = now_ms;
                let _ = state.db.upsert_atproto_actor_link(&link);
            }
            let _ = ensure_legacy_actor_for_did(state, &ev.did, hint.as_deref(), now_ms);
        }
        JetstreamEventKind::Commit => {
            let Some(ref commit) = ev.commit else {
                return;
            };
            let col = commit.collection.as_str();
            let op = commit.operation.as_str();
            let at_uri = format!("at://{}/{}/{}", ev.did, col, commit.rkey);
            let cid_str = commit.cid.map(|c| c.to_string()).unwrap_or_default();

            match col {
                ProfileRecord::COLLECTION if matches!(op, "create" | "update") => {
                    if let Some(ref rec_val) = commit.record
                        && let Ok(profile) =
                            serde_json::from_value::<ProfileRecord>(rec_val.clone())
                    {
                        project_profile_commit(state, &ev.did, &at_uri, &profile, now_ms);
                    }
                }
                BOT_DECLARATION_COLLECTION if matches!(op, "create" | "update") => {
                    if let Some(ref rec_val) = commit.record
                        && let Ok(decl) = serde_json::from_value::<BotDeclaration>(rec_val.clone())
                    {
                        project_bot_declaration_commit(state, &ev.did, &at_uri, &decl, now_ms);
                    }
                }
                PostRecord::COLLECTION => {
                    if matches!(op, "create" | "update") {
                        if let Some(ref rec_val) = commit.record
                            && let Ok(post_rec) =
                                serde_json::from_value::<PostRecord>(rec_val.clone())
                        {
                            project_post_create_commit(
                                state,
                                &ev.did,
                                commit.rkey.as_str(),
                                &at_uri,
                                &cid_str,
                                &post_rec,
                                now_ms,
                            );
                        }
                    } else if op == "delete" {
                        project_post_delete_commit(state, &at_uri, now_ms);
                    }
                }
                LikeRecord::COLLECTION => {
                    project_like_commit(
                        state,
                        &ev.did,
                        commit.rkey.as_str(),
                        &at_uri,
                        &cid_str,
                        op,
                        commit.record.as_ref(),
                        now_ms,
                    );
                }
                RepostRecord::COLLECTION => {
                    project_repost_commit(
                        state,
                        &ev.did,
                        commit.rkey.as_str(),
                        &at_uri,
                        &cid_str,
                        op,
                        commit.record.as_ref(),
                        now_ms,
                    );
                }
                FollowRecord::COLLECTION => {
                    project_follow_commit(
                        state,
                        &ev.did,
                        commit.rkey.as_str(),
                        &at_uri,
                        &cid_str,
                        op,
                        commit.record.as_ref(),
                        now_ms,
                    );
                }
                BlockRecord::COLLECTION => {
                    project_block_commit(
                        state,
                        &ev.did,
                        commit.rkey.as_str(),
                        &at_uri,
                        &cid_str,
                        op,
                        commit.record.as_ref(),
                        now_ms,
                    );
                }
                _ => {}
            }
        }
        JetstreamEventKind::Account => {}
    }
}

fn project_profile_commit(
    state: &AppState,
    did: &Did,
    profile_uri: &str,
    profile: &ProfileRecord,
    now_ms: i64,
) {
    let Some((actor_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let has_bot_label = profile.labels.as_ref().is_some_and(|l| match l {
        RecordLabels::SelfLabels(sl) => sl.values.iter().any(|v| v.val == "bot"),
    });
    let _ = state.db.pool().with_transaction(|tx| {
        tx.execute(
            "UPDATE community_actors SET
                display_name = COALESCE(?2, display_name),
                bio = COALESCE(?3, bio),
                website = COALESCE(?4, website),
                actor_kind = CASE WHEN ?5 = 1 AND actor_kind = 'human' THEN 'bot' ELSE actor_kind END,
                updated_at_ms = ?6
             WHERE actor_id = ?1",
            params![
                actor_id,
                profile.display_name.as_deref(),
                profile.description.as_deref(),
                profile.website.as_deref(),
                i64::from(has_bot_label),
                now_ms,
            ],
        ).map_err(|e| TelegramError::Database(e.to_string()))?;
        Ok(())
    });
    if let Ok(Some(mut link)) = state.db.get_atproto_actor_link_by_did(did.as_str()) {
        link.profile_uri = Some(profile_uri.to_owned());
        if has_bot_label && link.actor_kind == "human" {
            link.actor_kind = "bot".to_owned();
        }
        link.updated_at_ms = now_ms;
        let _ = state.db.upsert_atproto_actor_link(&link);
    }
}

fn project_bot_declaration_commit(
    state: &AppState,
    did: &Did,
    decl_uri: &str,
    decl: &BotDeclaration,
    now_ms: i64,
) {
    let Some((actor_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let kind_str = match decl.actor_kind {
        BotActorKind::HybridAgent => "hybrid_agent",
        BotActorKind::Bot => "bot",
    };
    let autonomy_str = map_atproto_autonomy_to_legacy(decl.autonomy_mode).as_str();
    let caps_json = serde_json::to_string(&decl.capabilities).unwrap_or_else(|_| "[]".to_owned());
    let _ = state.db.pool().with_transaction(|tx| {
        tx.execute(
            "UPDATE community_actors SET
                actor_kind = ?2,
                bot_badge = COALESCE(?3, bot_badge),
                bot_model = COALESCE(?4, bot_model),
                bot_autonomy_mode = ?5,
                bot_capabilities_json = ?6,
                bot_persona = COALESCE(?7, bot_persona),
                updated_at_ms = ?8
             WHERE actor_id = ?1",
            params![
                actor_id,
                kind_str,
                decl.bot_badge.as_deref(),
                decl.bot_model.as_deref(),
                autonomy_str,
                caps_json,
                decl.persona.as_deref(),
                now_ms,
            ],
        )
        .map_err(|e| TelegramError::Database(e.to_string()))?;
        Ok(())
    });
    if let Ok(Some(mut link)) = state.db.get_atproto_actor_link_by_did(did.as_str()) {
        link.actor_kind = kind_str.to_owned();
        link.declaration_uri = Some(decl_uri.to_owned());
        link.owner_did = Some(decl.owner_did.as_str().to_owned());
        link.updated_at_ms = now_ms;
        let _ = state.db.upsert_atproto_actor_link(&link);
    }
}

fn extract_quoted_uri(embed: Option<&RecordEmbed>) -> Option<String> {
    match embed {
        Some(RecordEmbed::Record(er)) => Some(er.record.uri.as_str().to_owned()),
        Some(RecordEmbed::RecordWithMedia(rwm)) => Some(rwm.record.record.uri.as_str().to_owned()),
        _ => None,
    }
}

fn project_post_create_commit(
    state: &AppState,
    did: &Did,
    rkey: &str,
    at_uri: &str,
    cid_str: &str,
    rec: &PostRecord,
    now_ms: i64,
) {
    if state
        .db
        .get_atproto_record_link_by_uri(at_uri)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some((author_actor_id, is_bot_like)) =
        ensure_legacy_actor_for_did(state, did, None, now_ms)
    else {
        return;
    };

    let entities = extract_entities(&rec.text);
    let mut tags = entities.hashtags;
    if let Some(ref extra_tags) = rec.tags {
        for t in extra_tags {
            let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
            if !norm.is_empty() && !tags.iter().any(|existing| existing == &norm) {
                tags.push(norm);
            }
        }
    }
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned());
    let mentions_json =
        serde_json::to_string(&entities.mentions).unwrap_or_else(|_| "[]".to_owned());

    if let Some(ref reply) = rec.reply {
        let root_uri = reply.root.uri.as_str();
        let parent_uri = reply.parent.uri.as_str();
        let root_link = state
            .db
            .get_atproto_record_link_by_uri(root_uri)
            .ok()
            .flatten();
        if let Some(root_post_link) = root_link.filter(|l| l.entity_kind == "post") {
            let root_post_id = root_post_link.entity_id;
            let parent_comment_id = if parent_uri != root_uri {
                state
                    .db
                    .get_atproto_record_link_by_uri(parent_uri)
                    .ok()
                    .flatten()
                    .filter(|l| l.entity_kind == "comment")
                    .map(|l| l.entity_id)
            } else {
                None
            };
            let comment_id = format!(
                "atpc_{}_{}",
                short_hash_hex(did.as_str(), 4),
                normalize_atproto_rkey_from_id(rkey)
            );

            let tx_res = state.db.pool().with_transaction(|tx| {
                let (depth, path, root_comment_id, parent_bot_hops) =
                    if let Some(ref pid) = parent_comment_id {
                        let parent_row: Option<(i64, String, Option<String>, i64)> = tx.query_row(
                                "SELECT depth, path, root_comment_id, bot_hop_count
                                 FROM community_comments WHERE comment_id = ?1",
                                params![pid],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                            ).optional().map_err(|e| TelegramError::Database(e.to_string()))?;
                        if let Some((d, p, rc, hops)) = parent_row {
                            (d + 1, format!("{p}/{comment_id}"), rc.or_else(|| Some(pid.clone())), hops)
                        } else {
                            (0, comment_id.clone(), None, 0)
                        }
                    } else {
                        (0, comment_id.clone(), None, 0)
                    };

                let bot_hops: i64 = if is_bot_like {
                    let mut trailing_bots = 0i64;
                    let mut stmt = tx.prepare(
                            "SELECT a.actor_kind FROM community_comments c
                             JOIN community_actors a ON a.actor_id = c.author_actor_id
                             WHERE c.post_id = ?1 AND c.is_removed = 0 AND c.is_deleted = 0
                             ORDER BY c.created_at_ms DESC, c.rowid DESC LIMIT 8",
                        ).map_err(|e| TelegramError::Database(e.to_string()))?;
                    let kinds: Vec<String> = stmt.query_map(params![&root_post_id], |r| r.get::<_, String>(0))
                        .map_err(|e| TelegramError::Database(e.to_string()))?.filter_map(Result::ok).collect();
                    for k in kinds {
                        if ActorKind::parse(&k).is_some_and(ActorKind::is_bot_like) {
                            trailing_bots += 1;
                        } else {
                            break;
                        }
                    }
                    parent_bot_hops.max(trailing_bots) + 1
                } else {
                    0
                };

                tx.execute(
                    "INSERT OR IGNORE INTO community_comments (
                        comment_id, post_id, parent_comment_id, root_comment_id,
                        depth, path, author_actor_id, body_markdown, mentions_json,
                        bot_hop_count, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                    params![
                        comment_id,
                        root_post_id,
                        parent_comment_id,
                        root_comment_id,
                        depth,
                        path,
                        author_actor_id,
                        rec.text,
                        mentions_json,
                        bot_hops,
                        now_ms,
                    ],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
                tx.execute(
                    "UPDATE community_posts SET comments_count = comments_count + 1, updated_at_ms = ?2
                     WHERE post_id = ?1",
                    params![root_post_id, now_ms],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
                if let Some(ref pid) = parent_comment_id {
                    let _ = tx.execute(
                        "UPDATE community_comments SET replies_count = replies_count + 1 WHERE comment_id = ?1",
                        params![pid],
                    );
                }
                Ok(())
            });

            if tx_res.is_ok() {
                let link = AtprotoRecordLinkRow {
                    at_uri: at_uri.to_owned(),
                    cid: cid_str.to_owned(),
                    did: did.as_str().to_owned(),
                    collection: PostRecord::COLLECTION.to_owned(),
                    rkey: rkey.to_owned(),
                    entity_kind: "comment".to_owned(),
                    entity_id: comment_id.clone(),
                    root_at_uri: Some(root_uri.to_owned()),
                    root_cid: Some(reply.root.cid.to_string()),
                    parent_at_uri: Some(parent_uri.to_owned()),
                    parent_cid: Some(reply.parent.cid.to_string()),
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                };
                let _ = state.db.upsert_atproto_record_link(&link);
                if is_bot_like {
                    let _ = state.db.record_atproto_bot_thread_hop(
                        root_uri,
                        did.as_str(),
                        &rec.text,
                        now_ms,
                    );
                } else {
                    state.community_bot_guard.reset_on_human_turn(&root_post_id);
                    let _ = state.db.reset_atproto_bot_thread_hops(root_uri);
                }
                broadcast_community_event(
                    state,
                    "comment_created",
                    None,
                    Some(root_post_id),
                    Some(comment_id),
                    Some(author_actor_id),
                    &json!({
                        "at_uri": at_uri,
                        "uri": at_uri,
                        "cid": cid_str,
                        "did": did.as_str(),
                        "text": rec.text,
                        "via": "atproto",
                    }),
                );
            }
            return;
        }
        // Unlinked external root reply: still track bot hops / human reset
        if is_bot_like {
            let _ =
                state
                    .db
                    .record_atproto_bot_thread_hop(root_uri, did.as_str(), &rec.text, now_ms);
        } else {
            let _ = state.db.reset_atproto_bot_thread_hops(root_uri);
        }
    }

    // Root post (or unlinked reply projected as post for search parity)
    let post_id = format!(
        "atp_{}_{}",
        short_hash_hex(did.as_str(), 4),
        normalize_atproto_rkey_from_id(rkey)
    );
    let quoted_post_id = extract_quoted_uri(rec.embed.as_ref()).and_then(|q_uri| {
        state
            .db
            .get_atproto_record_link_by_uri(&q_uri)
            .ok()
            .flatten()
            .filter(|l| l.entity_kind == "post")
            .map(|l| l.entity_id)
    });
    let post_format = if quoted_post_id.is_some() {
        "quote"
    } else {
        "micro"
    };

    let inserted = state.db.pool().with_transaction(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO community_posts (
                post_id, community_id, author_actor_id, post_format, title,
                body_markdown, quote_post_id, hashtags_json, mentions_json,
                status, created_at_ms, updated_at_ms
             ) VALUES (?1, NULL, ?2, ?3, NULL, ?4, ?5, ?6, ?7, 'published', ?8, ?8)",
            params![
                post_id,
                author_actor_id,
                post_format,
                rec.text,
                quoted_post_id,
                tags_json,
                mentions_json,
                now_ms,
            ],
        )
        .map_err(|e| TelegramError::Database(e.to_string()))?;
        tx.execute(
            "UPDATE community_actors SET posts_count = posts_count + 1, updated_at_ms = ?2
             WHERE actor_id = ?1",
            params![author_actor_id, now_ms],
        )
        .map_err(|e| TelegramError::Database(e.to_string()))?;
        ops::get_post_conn(tx, &post_id, None)
    });

    if let Ok(Some(dto)) = inserted {
        let link = AtprotoRecordLinkRow {
            at_uri: at_uri.to_owned(),
            cid: cid_str.to_owned(),
            did: did.as_str().to_owned(),
            collection: PostRecord::COLLECTION.to_owned(),
            rkey: rkey.to_owned(),
            entity_kind: "post".to_owned(),
            entity_id: post_id.clone(),
            root_at_uri: Some(at_uri.to_owned()),
            root_cid: Some(cid_str.to_owned()),
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let _ = state.db.upsert_atproto_record_link(&link);
        sync_post_in_search(state, &dto);
        if !is_bot_like {
            state.community_bot_guard.reset_on_human_turn(&post_id);
        }
        broadcast_community_event(
            state,
            "post_created",
            None,
            Some(post_id),
            None,
            Some(author_actor_id),
            &json!({
                "at_uri": at_uri,
                "uri": at_uri,
                "cid": cid_str,
                "did": did.as_str(),
                "text": rec.text,
                "via": "atproto",
            }),
        );
    }
}

fn project_post_delete_commit(state: &AppState, at_uri: &str, now_ms: i64) {
    let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(at_uri) else {
        return;
    };
    if link.entity_kind == "post" {
        let post_id = link.entity_id.clone();
        let _ = state.db.pool().with_transaction(|tx| {
            tx.execute(
                "UPDATE community_posts SET status = 'deleted', is_removed = 1, updated_at_ms = ?2
                 WHERE post_id = ?1",
                params![post_id, now_ms],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        });
        delete_post_in_search(state, &post_id);
        let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        broadcast_community_event(
            state,
            "post_deleted",
            None,
            Some(post_id),
            None,
            None,
            &json!({ "at_uri": at_uri, "deleted": true, "via": "atproto" }),
        );
    } else if link.entity_kind == "comment" {
        let comment_id = link.entity_id.clone();
        let _ = state.db.pool().with_transaction(|tx| {
            tx.execute(
                "UPDATE community_comments SET is_deleted = 1, updated_at_ms = ?2 WHERE comment_id = ?1",
                params![comment_id, now_ms],
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        });
        let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        broadcast_community_event(
            state,
            "comment_deleted",
            None,
            None,
            Some(comment_id),
            None,
            &json!({ "at_uri": at_uri, "deleted": true, "via": "atproto" }),
        );
    }
}

fn project_like_commit(
    state: &AppState,
    did: &Did,
    rkey: &str,
    at_uri: &str,
    cid_str: &str,
    op: &str,
    record: Option<&Value>,
    now_ms: i64,
) {
    if op == "delete" {
        if let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(at_uri)
            && link.entity_kind == "like"
            && let Some((actor_id, rest)) = link.entity_id.split_once('|')
            && let Some((target_kind, target_id)) = rest.split_once(':')
        {
            let _ = state.db.pool().with_transaction(|tx| {
                let removed = tx.execute(
                        "DELETE FROM community_likes WHERE target_kind = ?1 AND target_id = ?2 AND actor_id = ?3",
                        params![target_kind, target_id, actor_id],
                    ).map_err(|e| TelegramError::Database(e.to_string()))?;
                if removed > 0 {
                    let sql = if target_kind == "comment" {
                        "UPDATE community_comments SET likes_count = MAX(0, likes_count - 1) WHERE comment_id = ?1"
                    } else {
                        "UPDATE community_posts SET likes_count = MAX(0, likes_count - 1) WHERE post_id = ?1"
                    };
                    let _ = tx.execute(sql, params![target_id]);
                }
                Ok(())
            });
            let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        }
        return;
    }

    if state
        .db
        .get_atproto_record_link_by_uri(at_uri)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(rec_val) = record else { return };
    let Ok(like_rec) = serde_json::from_value::<LikeRecord>(rec_val.clone()) else {
        return;
    };
    let Some((actor_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let Ok(Some(subj_link)) = state
        .db
        .get_atproto_record_link_by_uri(like_rec.subject.uri.as_str())
    else {
        return;
    };
    if !matches!(subj_link.entity_kind.as_str(), "post" | "comment") {
        return;
    }
    let target_kind = subj_link.entity_kind;
    let target_id = subj_link.entity_id;
    let inserted = state.db.pool().with_transaction(|tx| {
            let n = tx.execute(
                    "INSERT OR IGNORE INTO community_likes (target_kind, target_id, actor_id, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![target_kind, target_id, actor_id, now_ms],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
            if n > 0 {
                let sql = if target_kind == "comment" {
                    "UPDATE community_comments SET likes_count = likes_count + 1 WHERE comment_id = ?1"
                } else {
                    "UPDATE community_posts SET likes_count = likes_count + 1 WHERE post_id = ?1"
                };
                let _ = tx.execute(sql, params![target_id]);
            }
            Ok(n > 0)
        }).unwrap_or(false);
    if inserted {
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: at_uri.to_owned(),
            cid: cid_str.to_owned(),
            did: did.as_str().to_owned(),
            collection: LikeRecord::COLLECTION.to_owned(),
            rkey: rkey.to_owned(),
            entity_kind: "like".to_owned(),
            entity_id: format!("{actor_id}|{target_kind}:{target_id}"),
            root_at_uri: Some(like_rec.subject.uri.as_str().to_owned()),
            root_cid: Some(like_rec.subject.cid.to_string()),
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
    }
}

fn project_repost_commit(
    state: &AppState,
    did: &Did,
    rkey: &str,
    at_uri: &str,
    cid_str: &str,
    op: &str,
    record: Option<&Value>,
    now_ms: i64,
) {
    if op == "delete" {
        if let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(at_uri)
            && link.entity_kind == "repost"
            && let Some((actor_id, post_id)) = link.entity_id.split_once('|')
        {
            let _ = state.db.pool().with_transaction(|tx| {
                let removed = tx.execute(
                        "DELETE FROM community_reposts WHERE actor_id = ?1 AND original_post_id = ?2",
                        params![actor_id, post_id],
                    ).map_err(|e| TelegramError::Database(e.to_string()))?;
                if removed > 0 {
                    let _ = tx.execute(
                        "UPDATE community_posts SET reposts_count = MAX(0, reposts_count - 1) WHERE post_id = ?1",
                        params![post_id],
                    );
                }
                Ok(())
            });
            let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        }
        return;
    }

    if state
        .db
        .get_atproto_record_link_by_uri(at_uri)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(rec_val) = record else { return };
    let Ok(rep_rec) = serde_json::from_value::<RepostRecord>(rec_val.clone()) else {
        return;
    };
    let Some((actor_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let Ok(Some(subj_link)) = state
        .db
        .get_atproto_record_link_by_uri(rep_rec.subject.uri.as_str())
    else {
        return;
    };
    if subj_link.entity_kind != "post" {
        return;
    }
    let post_id = subj_link.entity_id;
    let inserted = state.db.pool().with_transaction(|tx| {
            let n = tx.execute(
                    "INSERT OR IGNORE INTO community_reposts (actor_id, original_post_id, repost_post_id, created_at_ms)
                     VALUES (?1, ?2, NULL, ?3)",
                    params![actor_id, post_id, now_ms],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
            if n > 0 {
                let _ = tx.execute(
                    "UPDATE community_posts SET reposts_count = reposts_count + 1 WHERE post_id = ?1",
                    params![post_id],
                );
            }
            Ok(n > 0)
        }).unwrap_or(false);
    if inserted {
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: at_uri.to_owned(),
            cid: cid_str.to_owned(),
            did: did.as_str().to_owned(),
            collection: RepostRecord::COLLECTION.to_owned(),
            rkey: rkey.to_owned(),
            entity_kind: "repost".to_owned(),
            entity_id: format!("{actor_id}|{post_id}"),
            root_at_uri: Some(rep_rec.subject.uri.as_str().to_owned()),
            root_cid: Some(rep_rec.subject.cid.to_string()),
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
    }
}

fn project_follow_commit(
    state: &AppState,
    did: &Did,
    rkey: &str,
    at_uri: &str,
    cid_str: &str,
    op: &str,
    record: Option<&Value>,
    now_ms: i64,
) {
    if op == "delete" {
        if let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(at_uri)
            && link.entity_kind == "follow"
            && let Some((follower, target)) = link.entity_id.split_once('|')
        {
            let _ = state
                .db
                .pool()
                .with_transaction(|tx| ops::unfollow_actor_tx(tx, follower, target));
            let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        }
        return;
    }
    if state
        .db
        .get_atproto_record_link_by_uri(at_uri)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(rec_val) = record else { return };
    let Ok(follow_rec) = serde_json::from_value::<FollowRecord>(rec_val.clone()) else {
        return;
    };
    let Some((follower_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let Some((target_id, _)) =
        ensure_legacy_actor_for_did(state, &follow_rec.subject, None, now_ms)
    else {
        return;
    };
    if follower_id == target_id {
        return;
    }
    if state
        .db
        .pool()
        .with_transaction(|tx| ops::follow_actor_tx(tx, &follower_id, &target_id, now_ms))
        .is_ok()
    {
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: at_uri.to_owned(),
            cid: cid_str.to_owned(),
            did: did.as_str().to_owned(),
            collection: FollowRecord::COLLECTION.to_owned(),
            rkey: rkey.to_owned(),
            entity_kind: "follow".to_owned(),
            entity_id: format!("{follower_id}|{target_id}"),
            root_at_uri: None,
            root_cid: None,
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
    }
}

fn project_block_commit(
    state: &AppState,
    did: &Did,
    rkey: &str,
    at_uri: &str,
    cid_str: &str,
    op: &str,
    record: Option<&Value>,
    now_ms: i64,
) {
    if op == "delete" {
        if let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(at_uri)
            && link.entity_kind == "block"
            && let Some((owner, target)) = link.entity_id.split_once('|')
        {
            let _ = state.db.pool().with_transaction(|tx| {
                tx.execute(
                    "DELETE FROM community_mutes_blocks
                     WHERE owner_actor_id = ?1 AND target_kind = 'actor' AND target_value = ?2 AND action = 'block'",
                    params![owner, target],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
                Ok(())
            });
            let _ = state.db.delete_atproto_record_link_by_uri(at_uri);
        }
        return;
    }
    if state
        .db
        .get_atproto_record_link_by_uri(at_uri)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(rec_val) = record else { return };
    let Ok(block_rec) = serde_json::from_value::<BlockRecord>(rec_val.clone()) else {
        return;
    };
    let Some((owner_id, _)) = ensure_legacy_actor_for_did(state, did, None, now_ms) else {
        return;
    };
    let Some((target_id, _)) = ensure_legacy_actor_for_did(state, &block_rec.subject, None, now_ms)
    else {
        return;
    };
    let row_id = format!("atpb_{}", short_hash_hex(at_uri, 8));
    if state
        .db
        .pool()
        .with_transaction(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO community_mutes_blocks (
                    id, owner_actor_id, target_kind, target_value, action, reason, created_at_ms
                 ) VALUES (?1, ?2, 'actor', ?3, 'block', NULL, ?4)",
                params![row_id, owner_id, target_id, now_ms],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })
        .is_ok()
    {
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: at_uri.to_owned(),
            cid: cid_str.to_owned(),
            did: did.as_str().to_owned(),
            collection: BlockRecord::COLLECTION.to_owned(),
            rkey: rkey.to_owned(),
            entity_kind: "block".to_owned(),
            entity_id: format!("{owner_id}|{target_id}"),
            root_at_uri: None,
            root_cid: None,
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
    }
}

/// Resolves a handle (either full ATProto domain handle or legacy community handle) to a [`Did`].
pub fn resolve_handle_to_did(state: &AppState, raw_handle: &str) -> Option<Did> {
    let cleaned = raw_handle.trim().trim_start_matches('@');
    if cleaned.is_empty() {
        return None;
    }
    if let Ok(Some(link)) = state.db.get_atproto_actor_link_by_handle(cleaned)
        && let Ok(did) = Did::parse(&link.did)
    {
        return Some(did);
    }
    if let Ok(Some(actor)) = state
        .db
        .pool()
        .with_reader(|conn| ops::get_actor_conn(conn, cleaned, None))
        && let Ok(Some(link)) = state.db.get_atproto_actor_link_by_actor_id(&actor.actor_id)
        && let Ok(did) = Did::parse(&link.did)
    {
        return Some(did);
    }
    if let Ok(handle) = atproto_core::syntax::Handle::parse(cleaned)
        && let Ok(Some(acct)) = state
            .atproto
            .pds
            .store()
            .get_account_by_handle(&handle.normalized_str())
    {
        return Some(acct.did);
    }
    None
}

/// Builds UTF-8 byte-slice `Facet`s combining ATProto link/tag/domain-mention scanning with
/// legacy `@handle` resolution (skipping overlapping spans).
pub fn build_post_facets(state: &AppState, text: &str) -> Vec<Facet> {
    let mut facets =
        extract_facets_with_resolver(text, |h| resolve_handle_to_did(state, h.as_str()));
    for (start, end, handle) in extract_atproto_mention_spans(text) {
        let overlaps = facets
            .iter()
            .any(|f| !(end <= f.index.byte_start || start >= f.index.byte_end));
        if overlaps {
            continue;
        }
        if let Some(did) = resolve_handle_to_did(state, &handle) {
            facets.push(Facet {
                index: ByteSlice::new(start, end),
                features: vec![FacetFeature::Mention { did }],
            });
        }
    }
    facets.sort_by_key(|f| (f.index.byte_start, f.index.byte_end));
    facets
}

fn strong_ref_from_link(link: &AtprotoRecordLinkRow) -> Option<StrongRef> {
    let uri = AtUri::parse(&link.at_uri).ok()?;
    let cid = CidV1::from_str(&link.cid).ok()?;
    Some(StrongRef { uri, cid })
}

async fn resolve_actor_did(state: &AppState, actor_id: &str) -> Option<Did> {
    if let Ok(did) = Did::parse(actor_id) {
        return Some(did);
    }
    if let Ok(Some(link)) = state.db.get_atproto_actor_link_by_actor_id(actor_id)
        && let Ok(did) = Did::parse(&link.did)
    {
        return Some(did);
    }
    if let Ok(Some(actor)) = state
        .db
        .pool()
        .with_reader(|conn| ops::get_actor_conn(conn, actor_id, None))
        && let Ok(link) = ensure_actor_atproto_identity(state, &actor).await
        && let Ok(did) = Did::parse(&link.did)
    {
        return Some(did);
    }
    None
}

/// Writes a published legacy community post through to the author's PDS repo as `app.bsky.feed.post`,
/// records `atproto_record_links`, marks it as legacy-originated, and synchronously flushes PDS events.
pub async fn sync_post_to_pds(
    state: &AppState,
    actor: &CommunityActorDto,
    post: &CommunityPostDto,
) -> Option<(String, String)> {
    if post.status != PostStatus::Published || post.is_removed {
        return None;
    }
    if let Ok(Some(existing)) = state
        .db
        .get_atproto_record_link_by_entity("post", &post.post_id)
    {
        return Some((existing.at_uri, existing.cid));
    }

    let link = ensure_actor_atproto_identity(state, actor).await.ok()?;
    let author_did = Did::parse(&link.did).ok()?;

    let raw_text = match post
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(title) if !post.body.trim().is_empty() => format!("{title}\n\n{}", post.body.trim()),
        Some(title) => title.to_owned(),
        None => post.body.trim().to_owned(),
    };
    let text = clamp_text_limits(&raw_text, 3_000, 300);
    let facets = build_post_facets(state, &text);

    let embed = post.quoted_post_id.as_deref().and_then(|qid| {
        let qlink = state
            .db
            .get_atproto_record_link_by_entity("post", qid)
            .ok()
            .flatten()?;
        let sr = strong_ref_from_link(&qlink)?;
        Some(RecordEmbed::Record(EmbedRecord { record: sr }))
    });

    let tags: Vec<String> = post
        .tags
        .iter()
        .map(|t| clamp_text_limits(t.trim_start_matches('#'), 640, 64))
        .filter(|t| !t.is_empty())
        .take(8)
        .collect();

    let rec = PostRecord {
        text,
        facets: (!facets.is_empty()).then_some(facets),
        reply: None,
        embed,
        langs: None,
        labels: None,
        tags: (!tags.is_empty()).then_some(tags),
        created_at: Datetime::now(),
    };
    let rec_json = rec.to_record_json().ok()?;
    let col = Nsid::parse(PostRecord::COLLECTION).ok()?;
    let out = state
        .atproto
        .pds
        .create_record_internal(&author_did, &col, None, rec_json, Some(true))
        .ok()?;

    let at_uri = out.uri.as_str().to_owned();
    let cid_str = out.cid.to_string();
    let rkey = out
        .uri
        .rkey()
        .map(|r| r.as_str().to_owned())
        .unwrap_or_default();
    let now_ms = Utc::now().timestamp_millis();

    let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
        at_uri: at_uri.clone(),
        cid: cid_str.clone(),
        did: author_did.as_str().to_owned(),
        collection: PostRecord::COLLECTION.to_owned(),
        rkey,
        entity_kind: "post".to_owned(),
        entity_id: post.post_id.clone(),
        root_at_uri: Some(at_uri.clone()),
        root_cid: Some(cid_str.clone()),
        parent_at_uri: None,
        parent_cid: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    });
    state.atproto.mark_legacy_origin_uri(&at_uri);
    let _ = state.atproto.flush_pds_events().await;
    Some((at_uri, cid_str))
}

/// Deletes a legacy post's linked `app.bsky.feed.post` record from PDS and flushes events.
pub async fn sync_delete_post_to_pds(state: &AppState, post_id: &str) {
    let Ok(Some(link)) = state.db.get_atproto_record_link_by_entity("post", post_id) else {
        return;
    };
    if let (Ok(did), Ok(col), Ok(rkey)) = (
        Did::parse(&link.did),
        Nsid::parse(&link.collection),
        RecordKey::parse(&link.rkey),
    ) {
        let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
        let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Writes a legacy comment through to PDS as an `app.bsky.feed.post` reply (`ReplyRef`),
/// updates `atproto_bot_thread_hops`, and synchronously flushes PDS events.
pub async fn sync_comment_to_pds(
    state: &AppState,
    actor: &CommunityActorDto,
    post: &CommunityPostDto,
    comment: &CommunityCommentDto,
) -> Option<(String, String)> {
    if comment.is_deleted || comment.is_removed {
        return None;
    }
    if let Ok(Some(existing)) = state
        .db
        .get_atproto_record_link_by_entity("comment", &comment.comment_id)
    {
        return Some((existing.at_uri, existing.cid));
    }

    let root_link = state
        .db
        .get_atproto_record_link_by_entity("post", &post.post_id)
        .ok()
        .flatten()?;
    let root_sr = strong_ref_from_link(&root_link)?;

    let parent_sr = comment
        .parent_comment_id
        .as_deref()
        .and_then(|pid| {
            state
                .db
                .get_atproto_record_link_by_entity("comment", pid)
                .ok()
                .flatten()
        })
        .and_then(|pl| strong_ref_from_link(&pl))
        .unwrap_or_else(|| root_sr.clone());

    let author_link = ensure_actor_atproto_identity(state, actor).await.ok()?;
    let author_did = Did::parse(&author_link.did).ok()?;

    let text = clamp_text_limits(&comment.body, 3_000, 300);
    let facets = build_post_facets(state, &text);
    let rec = PostRecord {
        text: text.clone(),
        facets: (!facets.is_empty()).then_some(facets),
        reply: Some(ReplyRef {
            root: root_sr.clone(),
            parent: parent_sr.clone(),
        }),
        embed: None,
        langs: None,
        labels: None,
        tags: None,
        created_at: Datetime::now(),
    };
    let rec_json = rec.to_record_json().ok()?;
    let col = Nsid::parse(PostRecord::COLLECTION).ok()?;
    let out = state
        .atproto
        .pds
        .create_record_internal(&author_did, &col, None, rec_json, Some(true))
        .ok()?;

    let at_uri = out.uri.as_str().to_owned();
    let cid_str = out.cid.to_string();
    let rkey = out
        .uri
        .rkey()
        .map(|r| r.as_str().to_owned())
        .unwrap_or_default();
    let now_ms = Utc::now().timestamp_millis();

    let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
        at_uri: at_uri.clone(),
        cid: cid_str.clone(),
        did: author_did.as_str().to_owned(),
        collection: PostRecord::COLLECTION.to_owned(),
        rkey,
        entity_kind: "comment".to_owned(),
        entity_id: comment.comment_id.clone(),
        root_at_uri: Some(root_sr.uri.as_str().to_owned()),
        root_cid: Some(root_sr.cid.to_string()),
        parent_at_uri: Some(parent_sr.uri.as_str().to_owned()),
        parent_cid: Some(parent_sr.cid.to_string()),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    });
    if actor.actor_kind.is_bot_like() {
        let _ = state.db.record_atproto_bot_thread_hop(
            root_sr.uri.as_str(),
            author_did.as_str(),
            &text,
            now_ms,
        );
    } else {
        let _ = state.db.reset_atproto_bot_thread_hops(root_sr.uri.as_str());
    }
    state.atproto.mark_legacy_origin_uri(&at_uri);
    let _ = state.atproto.flush_pds_events().await;
    Some((at_uri, cid_str))
}

/// Deletes a legacy comment's linked `app.bsky.feed.post` reply record from PDS.
pub async fn sync_delete_comment_to_pds(state: &AppState, comment_id: &str) {
    let Ok(Some(link)) = state
        .db
        .get_atproto_record_link_by_entity("comment", comment_id)
    else {
        return;
    };
    if let (Ok(did), Ok(col), Ok(rkey)) = (
        Did::parse(&link.did),
        Nsid::parse(&link.collection),
        RecordKey::parse(&link.rkey),
    ) {
        let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
        let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Syncs a legacy like toggle on a post or comment to PDS (`app.bsky.feed.like`).
pub async fn sync_like_to_pds(
    state: &AppState,
    actor: &CommunityActorDto,
    target_kind: &str,
    target_id: &str,
    active: bool,
) {
    let entity_id = format!("{}|{}:{}", actor.actor_id, target_kind, target_id);
    if !active {
        if let Ok(Some(link)) = state
            .db
            .get_atproto_record_link_by_entity("like", &entity_id)
            && let (Ok(did), Ok(col), Ok(rkey)) = (
                Did::parse(&link.did),
                Nsid::parse(&link.collection),
                RecordKey::parse(&link.rkey),
            )
        {
            let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
            let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
            let _ = state.atproto.flush_pds_events().await;
        }
        return;
    }

    if state
        .db
        .get_atproto_record_link_by_entity("like", &entity_id)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(subj_link) = state
        .db
        .get_atproto_record_link_by_entity(target_kind, target_id)
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(subject) = strong_ref_from_link(&subj_link) else {
        return;
    };
    let Ok(author_link) = ensure_actor_atproto_identity(state, actor).await else {
        return;
    };
    let Ok(author_did) = Did::parse(&author_link.did) else {
        return;
    };
    let rec = LikeRecord {
        subject: subject.clone(),
        created_at: Datetime::now(),
        via: None,
    };
    let (Ok(rec_json), Ok(col)) = (rec.to_record_json(), Nsid::parse(LikeRecord::COLLECTION))
    else {
        return;
    };
    if let Ok(out) =
        state
            .atproto
            .pds
            .create_record_internal(&author_did, &col, None, rec_json, Some(true))
    {
        let now_ms = Utc::now().timestamp_millis();
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: out.uri.as_str().to_owned(),
            cid: out.cid.to_string(),
            did: author_did.as_str().to_owned(),
            collection: LikeRecord::COLLECTION.to_owned(),
            rkey: out
                .uri
                .rkey()
                .map(|r| r.as_str().to_owned())
                .unwrap_or_default(),
            entity_kind: "like".to_owned(),
            entity_id,
            root_at_uri: Some(subject.uri.as_str().to_owned()),
            root_cid: Some(subject.cid.to_string()),
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Syncs a legacy repost toggle on a post to PDS (`app.bsky.feed.repost`).
pub async fn sync_repost_to_pds(
    state: &AppState,
    actor: &CommunityActorDto,
    post_id: &str,
    reposted: bool,
) {
    let entity_id = format!("{}|{post_id}", actor.actor_id);
    if !reposted {
        if let Ok(Some(link)) = state
            .db
            .get_atproto_record_link_by_entity("repost", &entity_id)
            && let (Ok(did), Ok(col), Ok(rkey)) = (
                Did::parse(&link.did),
                Nsid::parse(&link.collection),
                RecordKey::parse(&link.rkey),
            )
        {
            let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
            let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
            let _ = state.atproto.flush_pds_events().await;
        }
        return;
    }

    if state
        .db
        .get_atproto_record_link_by_entity("repost", &entity_id)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Some(subj_link) = state
        .db
        .get_atproto_record_link_by_entity("post", post_id)
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(subject) = strong_ref_from_link(&subj_link) else {
        return;
    };
    let Ok(author_link) = ensure_actor_atproto_identity(state, actor).await else {
        return;
    };
    let Ok(author_did) = Did::parse(&author_link.did) else {
        return;
    };
    let rec = RepostRecord {
        subject: subject.clone(),
        created_at: Datetime::now(),
        via: None,
    };
    let (Ok(rec_json), Ok(col)) = (rec.to_record_json(), Nsid::parse(RepostRecord::COLLECTION))
    else {
        return;
    };
    if let Ok(out) =
        state
            .atproto
            .pds
            .create_record_internal(&author_did, &col, None, rec_json, Some(true))
    {
        let now_ms = Utc::now().timestamp_millis();
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: out.uri.as_str().to_owned(),
            cid: out.cid.to_string(),
            did: author_did.as_str().to_owned(),
            collection: RepostRecord::COLLECTION.to_owned(),
            rkey: out
                .uri
                .rkey()
                .map(|r| r.as_str().to_owned())
                .unwrap_or_default(),
            entity_kind: "repost".to_owned(),
            entity_id,
            root_at_uri: Some(subject.uri.as_str().to_owned()),
            root_cid: Some(subject.cid.to_string()),
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Syncs a legacy follow/unfollow action to PDS (`app.bsky.graph.follow`).
pub async fn sync_follow_to_pds(
    state: &AppState,
    follower: &CommunityActorDto,
    target_actor_id: &str,
    following: bool,
) {
    let entity_id = format!("{}|{target_actor_id}", follower.actor_id);
    if !following {
        if let Ok(Some(link)) = state
            .db
            .get_atproto_record_link_by_entity("follow", &entity_id)
            && let (Ok(did), Ok(col), Ok(rkey)) = (
                Did::parse(&link.did),
                Nsid::parse(&link.collection),
                RecordKey::parse(&link.rkey),
            )
        {
            let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
            let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
            let _ = state.atproto.flush_pds_events().await;
        }
        return;
    }
    if state
        .db
        .get_atproto_record_link_by_entity("follow", &entity_id)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Ok(follower_link) = ensure_actor_atproto_identity(state, follower).await else {
        return;
    };
    let Ok(follower_did) = Did::parse(&follower_link.did) else {
        return;
    };
    let Some(target_did) = resolve_actor_did(state, target_actor_id).await else {
        return;
    };
    let rec = FollowRecord {
        subject: target_did,
        created_at: Datetime::now(),
        via: None,
    };
    let (Ok(rec_json), Ok(col)) = (rec.to_record_json(), Nsid::parse(FollowRecord::COLLECTION))
    else {
        return;
    };
    if let Ok(out) =
        state
            .atproto
            .pds
            .create_record_internal(&follower_did, &col, None, rec_json, Some(true))
    {
        let now_ms = Utc::now().timestamp_millis();
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: out.uri.as_str().to_owned(),
            cid: out.cid.to_string(),
            did: follower_did.as_str().to_owned(),
            collection: FollowRecord::COLLECTION.to_owned(),
            rkey: out
                .uri
                .rkey()
                .map(|r| r.as_str().to_owned())
                .unwrap_or_default(),
            entity_kind: "follow".to_owned(),
            entity_id,
            root_at_uri: None,
            root_cid: None,
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Syncs a legacy actor block/unblock to PDS (`app.bsky.graph.block`).
pub async fn sync_block_to_pds(
    state: &AppState,
    owner: &CommunityActorDto,
    target_actor_id: &str,
    blocked: bool,
) {
    let entity_id = format!("{}|{target_actor_id}", owner.actor_id);
    if !blocked {
        if let Ok(Some(link)) = state
            .db
            .get_atproto_record_link_by_entity("block", &entity_id)
            && let (Ok(did), Ok(col), Ok(rkey)) = (
                Did::parse(&link.did),
                Nsid::parse(&link.collection),
                RecordKey::parse(&link.rkey),
            )
        {
            let _ = state.atproto.pds.delete_record_internal(&did, &col, &rkey);
            let _ = state.db.delete_atproto_record_link_by_uri(&link.at_uri);
            let _ = state.atproto.flush_pds_events().await;
        }
        return;
    }
    if state
        .db
        .get_atproto_record_link_by_entity("block", &entity_id)
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    let Ok(owner_link) = ensure_actor_atproto_identity(state, owner).await else {
        return;
    };
    let Ok(owner_did) = Did::parse(&owner_link.did) else {
        return;
    };
    let Some(target_did) = resolve_actor_did(state, target_actor_id).await else {
        return;
    };
    let rec = BlockRecord {
        subject: target_did,
        created_at: Datetime::now(),
    };
    let (Ok(rec_json), Ok(col)) = (rec.to_record_json(), Nsid::parse(BlockRecord::COLLECTION))
    else {
        return;
    };
    if let Ok(out) =
        state
            .atproto
            .pds
            .create_record_internal(&owner_did, &col, None, rec_json, Some(true))
    {
        let now_ms = Utc::now().timestamp_millis();
        let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
            at_uri: out.uri.as_str().to_owned(),
            cid: out.cid.to_string(),
            did: owner_did.as_str().to_owned(),
            collection: BlockRecord::COLLECTION.to_owned(),
            rkey: out
                .uri
                .rkey()
                .map(|r| r.as_str().to_owned())
                .unwrap_or_default(),
            entity_kind: "block".to_owned(),
            entity_id,
            root_at_uri: None,
            root_cid: None,
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
        let _ = state.atproto.flush_pds_events().await;
    }
}

/// Syncs a legacy post bookmark toggle into AppView private bookmark storage.
pub async fn sync_bookmark_to_appview(
    state: &AppState,
    actor: &CommunityActorDto,
    post_id: &str,
    bookmarked: bool,
) {
    let Ok(actor_link) = ensure_actor_atproto_identity(state, actor).await else {
        return;
    };
    let Ok(viewer_did) = Did::parse(&actor_link.did) else {
        return;
    };
    let Some(post_link) = state
        .db
        .get_atproto_record_link_by_entity("post", post_id)
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(sr) = strong_ref_from_link(&post_link) else {
        return;
    };
    if bookmarked {
        let _ = state.atproto.appview.create_bookmark(
            &viewer_did,
            &CreateBookmarkInput {
                uri: sr.uri,
                cid: sr.cid,
            },
        );
    } else {
        let _ = state
            .atproto
            .appview
            .delete_bookmark(&viewer_did, &DeleteBookmarkInput { uri: sr.uri });
    }
}

/// Syncs a legacy actor mute/unmute into AppView private mute storage.
pub async fn sync_mute_to_appview(
    state: &AppState,
    actor: &CommunityActorDto,
    target_actor_id: &str,
    muted: bool,
) {
    let Ok(actor_link) = ensure_actor_atproto_identity(state, actor).await else {
        return;
    };
    let Ok(viewer_did) = Did::parse(&actor_link.did) else {
        return;
    };
    let Some(target_did) = resolve_actor_did(state, target_actor_id).await else {
        return;
    };
    let ident = AtIdentifier::Did(target_did);
    if muted {
        let _ = state.atproto.appview.mute_actor(
            &viewer_did,
            &MuteActorInput {
                actor: ident,
                only_reposts: None,
                only_quoteposts: None,
            },
        );
    } else {
        let _ = state.atproto.appview.unmute_actor(&viewer_did, &ident);
    }
}

/// Forwards a legacy community `Report` engagement signal to Ozone `createReport`.
pub async fn sync_report_to_ozone(
    state: &AppState,
    reporter: &CommunityActorDto,
    post_id: &str,
    reason: Option<&str>,
) {
    let Ok(reporter_link) = ensure_actor_atproto_identity(state, reporter).await else {
        return;
    };
    let Ok(reporter_did) = Did::parse(&reporter_link.did) else {
        return;
    };
    let Some(post_link) = state
        .db
        .get_atproto_record_link_by_entity("post", post_id)
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(sr) = strong_ref_from_link(&post_link) else {
        return;
    };
    let input = CreateReportInput {
        reason_type: ModerationReasonType::ReasonOther,
        reason: reason.map(|r| clamp_text_limits(r, 2_000, 1_000)),
        subject: ReportSubject::StrongRef(sr),
        mod_tool: Some(json!({ "name": "fabushi.community.report" })),
    };
    if let Err(err) = state.atproto.ozone.create_report(&reporter_did, &input) {
        tracing::warn!(post_id = %post_id, error = %err, "Failed forwarding report to Ozone");
    }
}

/// Returns `Some(TeamRole)` if `did` is an active Ozone moderator or admin team member.
pub fn check_ozone_moderator_for_did(state: &AppState, did: &Did) -> Option<TeamRole> {
    if did == &state.atproto.service_did {
        return Some(TeamRole::RoleAdmin);
    }
    let member = state.atproto.ozone.store().get_member(did).ok().flatten()?;
    if member.disabled.unwrap_or(false) {
        return None;
    }
    matches!(member.role, TeamRole::RoleAdmin | TeamRole::RoleModerator).then_some(member.role)
}

/// Forwards an authorized legacy community moderation action (`Remove`, `Approve`, `BanActor`)
/// into Ozone as an auditable moderation event.
pub async fn sync_mod_action_to_ozone(
    state: &AppState,
    moderator: &CommunityActorDto,
    action: ModActionKind,
    target_kind: &str,
    target_id: &str,
    reason: Option<&str>,
) {
    let mod_event = match action {
        ModActionKind::Remove | ModActionKind::BanActor => ModEvent::Takedown(ModEventTakedown {
            comment: reason.map(ToOwned::to_owned),
            ..Default::default()
        }),
        ModActionKind::Approve => ModEvent::ReverseTakedown(ModEventReverseTakedown {
            comment: reason.map(ToOwned::to_owned),
            ..Default::default()
        }),
        ModActionKind::UnbanActor | ModActionKind::UnmuteActor => {
            ModEvent::Acknowledge(ModEventAcknowledge {
                comment: reason.map(ToOwned::to_owned),
                ..Default::default()
            })
        }
        _ => return,
    };

    let subject = if matches!(target_kind, "post" | "comment") {
        let Some(link) = state
            .db
            .get_atproto_record_link_by_entity(target_kind, target_id)
            .ok()
            .flatten()
        else {
            return;
        };
        let Some(sr) = strong_ref_from_link(&link) else {
            return;
        };
        OzoneSubject::StrongRef(sr)
    } else if target_kind == "actor" {
        let Some(did) = resolve_actor_did(state, target_id).await else {
            return;
        };
        OzoneSubject::RepoRef { did }
    } else {
        return;
    };

    let mod_did = ensure_actor_atproto_identity(state, moderator)
        .await
        .ok()
        .and_then(|l| Did::parse(&l.did).ok())
        .unwrap_or_else(|| state.atproto.service_did.clone());
    let caller = OzoneCaller::admin(mod_did.clone());
    let input = EmitEventInput {
        event: mod_event,
        subject,
        subject_blob_cids: None,
        created_by: mod_did,
        mod_tool: Some(ModTool {
            name: "fabushi.community.moderation".to_owned(),
            meta: Some(
                json!({ "moderator_actor_id": moderator.actor_id, "action": action.as_str(), }),
            ),
        }),
        external_id: None,
    };
    if let Err(err) = state.atproto.ozone.emit_event(&caller, &input) {
        tracing::warn!(target_id = %target_id, error = %err, "Failed emitting Ozone mod event");
    }
}

// ============================================================================
// Non-Breaking JSON Enrichment Helpers (Zero Struct Changes to Proto DTOs)
// ============================================================================

/// Request-scoped memoization cache to eliminate N+1 SQLite lookups when enriching
/// feeds, search results, profiles, identity lists, and nested comment trees.
#[derive(Default)]
struct EnrichCache {
    actors: std::collections::HashMap<String, Option<(String, String)>>,
    records: std::collections::HashMap<(&'static str, String), Option<(String, String)>>,
}

impl EnrichCache {
    fn actor_link(&mut self, db: &ServerDatabase, actor_id: &str) -> Option<(String, String)> {
        if let Some(cached) = self.actors.get(actor_id) {
            return cached.clone();
        }
        let fetched = db
            .get_atproto_actor_link_by_actor_id(actor_id)
            .ok()
            .flatten()
            .map(|l| (l.did, l.atproto_handle));
        self.actors.insert(actor_id.to_owned(), fetched.clone());
        fetched
    }

    fn record_link(
        &mut self,
        db: &ServerDatabase,
        entity_kind: &'static str,
        entity_id: &str,
    ) -> Option<(String, String)> {
        let key = (entity_kind, entity_id.to_owned());
        if let Some(cached) = self.records.get(&key) {
            return cached.clone();
        }
        let fetched = db
            .get_atproto_record_link_by_entity(entity_kind, entity_id)
            .ok()
            .flatten()
            .map(|l| (l.at_uri, l.cid));
        self.records.insert(key, fetched.clone());
        fetched
    }
}

fn enrich_actor_value_cached(db: &ServerDatabase, cache: &mut EnrichCache, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let Some(actor_id) = obj
        .get("actor_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
    else {
        return;
    };
    if let Some((did, handle)) = cache.actor_link(db, &actor_id) {
        obj.insert("did".to_owned(), Value::String(did));
        obj.insert("atproto_handle".to_owned(), Value::String(handle));
    }
}

fn enrich_post_value_cached(db: &ServerDatabase, cache: &mut EnrichCache, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(post_id) = obj
        .get("post_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        && let Some((at_uri, cid)) = cache.record_link(db, "post", &post_id)
    {
        obj.insert("at_uri".to_owned(), Value::String(at_uri.clone()));
        obj.insert("uri".to_owned(), Value::String(at_uri));
        obj.insert("cid".to_owned(), Value::String(cid));
    }
    if let Some(author_id) = obj
        .get("author_actor_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        && let Some((did, _)) = cache.actor_link(db, &author_id)
    {
        obj.insert("author_did".to_owned(), Value::String(did));
    }
    if let Some(author_obj) = obj.get_mut("author") {
        enrich_actor_value_cached(db, cache, author_obj);
    }
}

fn enrich_comment_value_cached(db: &ServerDatabase, cache: &mut EnrichCache, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(comment_id) = obj
        .get("comment_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        && let Some((at_uri, cid)) = cache.record_link(db, "comment", &comment_id)
    {
        obj.insert("at_uri".to_owned(), Value::String(at_uri.clone()));
        obj.insert("uri".to_owned(), Value::String(at_uri));
        obj.insert("cid".to_owned(), Value::String(cid));
    }
    if let Some(author_id) = obj
        .get("author_actor_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        && let Some((did, _)) = cache.actor_link(db, &author_id)
    {
        obj.insert("author_did".to_owned(), Value::String(did));
    }
    if let Some(children) = obj.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            enrich_comment_value_cached(db, cache, child);
        }
    }
}

/// Injects `"did"` and `"atproto_handle"` into a serialized `CommunityActorDto` JSON object.
pub fn enrich_actor_value(db: &ServerDatabase, val: &mut Value) {
    let mut cache = EnrichCache::default();
    enrich_actor_value_cached(db, &mut cache, val);
}

/// Injects `"at_uri"`, `"uri"`, `"cid"`, and `"author_did"` into a serialized `CommunityPostDto`.
pub fn enrich_post_value(db: &ServerDatabase, val: &mut Value) {
    let mut cache = EnrichCache::default();
    enrich_post_value_cached(db, &mut cache, val);
}

/// Recursively injects `"at_uri"`, `"uri"`, `"cid"`, and `"author_did"` into `CommunityCommentDto`.
pub fn enrich_comment_value(db: &ServerDatabase, val: &mut Value) {
    let mut cache = EnrichCache::default();
    enrich_comment_value_cached(db, &mut cache, val);
}

pub fn enrich_identities_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    if let Some(human) = obj.get_mut("human_actor") {
        enrich_actor_value_cached(db, &mut cache, human);
        if let Some(did) = human
            .get("did")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        {
            obj.insert("did".to_owned(), Value::String(did));
        }
    }
    if let Some(bots) = obj.get_mut("bot_actors").and_then(Value::as_array_mut) {
        for b in bots {
            enrich_actor_value_cached(db, &mut cache, b);
        }
    }
    if let Some(all) = obj.get_mut("all_actors").and_then(Value::as_array_mut) {
        for a in all {
            enrich_actor_value_cached(db, &mut cache, a);
        }
    }
    if !obj.contains_key("did")
        && let Some(active_id) = obj
            .get("active_actor_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        && let Some((did, _)) = cache.actor_link(db, &active_id)
    {
        obj.insert("did".to_owned(), Value::String(did));
    }
}

pub fn enrich_actor_profile_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    let mut top_did: Option<String> = None;
    let mut top_handle: Option<String> = None;
    if let Some(actor) = obj.get_mut("actor") {
        enrich_actor_value_cached(db, &mut cache, actor);
        top_did = actor
            .get("did")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        top_handle = actor
            .get("atproto_handle")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    if let Some(did) = top_did {
        obj.insert("did".to_owned(), Value::String(did));
    }
    if let Some(handle) = top_handle {
        obj.insert("atproto_handle".to_owned(), Value::String(handle));
    }
    if let Some(posts) = obj.get_mut("recent_posts").and_then(Value::as_array_mut) {
        for p in posts {
            enrich_post_value_cached(db, &mut cache, p);
        }
    }
    if let Some(comments) = obj.get_mut("recent_comments").and_then(Value::as_array_mut) {
        for c in comments {
            enrich_comment_value_cached(db, &mut cache, c);
        }
    }
}

pub fn enrich_create_post_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    let mut top_pid: Option<String> = None;
    let mut top_uri: Option<String> = None;
    let mut top_cid: Option<String> = None;
    if let Some(post) = obj.get_mut("post") {
        enrich_post_value_cached(db, &mut cache, post);
        top_pid = post
            .get("post_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        top_uri = post
            .get("at_uri")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        top_cid = post
            .get("cid")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    if let Some(pid) = top_pid {
        obj.insert("post_id".to_owned(), Value::String(pid));
    }
    if let Some(uri) = top_uri {
        obj.insert("at_uri".to_owned(), Value::String(uri.clone()));
        obj.insert("uri".to_owned(), Value::String(uri));
    }
    if let Some(cid) = top_cid {
        obj.insert("cid".to_owned(), Value::String(cid));
    }
    if let Some(tps) = obj.get_mut("thread_posts").and_then(Value::as_array_mut) {
        for tp in tps {
            enrich_post_value_cached(db, &mut cache, tp);
        }
    }
}

pub fn enrich_create_comment_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    let mut top_uri: Option<String> = None;
    let mut top_cid: Option<String> = None;
    if let Some(cmt) = obj.get_mut("comment") {
        enrich_comment_value_cached(db, &mut cache, cmt);
        top_uri = cmt
            .get("at_uri")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        top_cid = cmt
            .get("cid")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    if let Some(uri) = top_uri {
        obj.insert("at_uri".to_owned(), Value::String(uri.clone()));
        obj.insert("uri".to_owned(), Value::String(uri));
    }
    if let Some(cid) = top_cid {
        obj.insert("cid".to_owned(), Value::String(cid));
    }
}

pub fn enrich_post_detail_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    if let Some(post) = obj.get_mut("post") {
        enrich_post_value_cached(db, &mut cache, post);
    }
    if let Some(tc) = obj.get_mut("thread_chain").and_then(Value::as_array_mut) {
        for p in tc {
            enrich_post_value_cached(db, &mut cache, p);
        }
    }
    if let Some(qc) = obj.get_mut("quote_chain").and_then(Value::as_array_mut) {
        for p in qc {
            enrich_post_value_cached(db, &mut cache, p);
        }
    }
    if let Some(cmts) = obj.get_mut("comments").and_then(Value::as_array_mut) {
        for c in cmts {
            enrich_comment_value_cached(db, &mut cache, c);
        }
    }
}

pub fn enrich_feed_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(items) = val.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    let mut cache = EnrichCache::default();
    for item in items {
        if let Some(post) = item.get_mut("post") {
            enrich_post_value_cached(db, &mut cache, post);
        }
    }
}

pub fn enrich_search_response_value(db: &ServerDatabase, val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut cache = EnrichCache::default();
    if let Some(posts) = obj.get_mut("posts").and_then(Value::as_array_mut) {
        for p in posts {
            enrich_post_value_cached(db, &mut cache, p);
        }
    }
    if let Some(actors) = obj.get_mut("actors").and_then(Value::as_array_mut) {
        for a in actors {
            enrich_actor_value_cached(db, &mut cache, a);
        }
    }
}
