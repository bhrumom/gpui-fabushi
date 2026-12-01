//! Jetstream AI Bot Runner (`BSKY-F18`).
//!
//! Consumes `RelayService::subscribe_jetstream()` using ONLY `Weak<AppState>` +
//! `gateway_hub.subscribe_shutdown()`, enforces a 250ms Threadgate settling window,
//! validates Threadgate / Postgate / bi-directional Block / Ozone takedowns,
//! enforces unified 5-hop `BotLoopGuard` + 30s cooldown + 0.85 Jaccard echo & `[PASS]`
//! outbound turn review, and commits signed ATProto replies into each bot's PDS repo.

use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::Duration;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::feed::{PostRecord, ReplyRef};
use atproto_core::lexicon::app_bsky::richtext::FacetFeature;
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::com_atproto::sync::{JetstreamEvent, JetstreamEventKind};
use atproto_core::syntax::{AtUri, Datetime, Did, Nsid};
use bsky_appview::safety::{
    can_reply_under_threadgate, is_embedding_disabled_by_postgate, resolve_block_status,
};
use chrono::Utc;
use gpui_telegram_community::atproto_compat::{
    canonical_bot_thread_key, extract_atproto_mention_handles,
};
use gpui_telegram_community::bot_runtime::{
    BotLoopGuard, DEFAULT_BOT_COOLDOWN_MS, DEFAULT_BOT_DUPLICATE_THRESHOLD,
    DEFAULT_BOT_MAX_LOOP_HOPS,
};
use gpui_telegram_community::store::ops;
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CommentSort, CommunityActorDto, CommunityPostDto, PostFormat,
    PostStatus, VerifiedTier,
};
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use tokio::sync::broadcast;

use super::identity::clamp_text_limits;
use super::projector::build_post_facets;
use crate::db::AtprotoBotRuntimeStateRow;
use crate::routes::community::bot_dispatch::{check_bot_comment_loop_guard, generate_bot_reply_text};
use crate::server::AppState;

const THREADGATE_SETTLE_MS: u64 = 250;

/// Spawns the single Jetstream AI Bot Runner background task per `AppState`.
///
/// Captures ONLY `Weak<AppState>` and `shutdown_rx` so `AppState::shutdown()` drains with
/// `weak_state.strong_count() == 0`.
pub fn spawn_jetstream_bot_runner(state: &Arc<AppState>) {
    if !state.atproto.try_start_bot_runner() {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let weak_state: Weak<AppState> = Arc::downgrade(state);
    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();
    let mut js_rx = state.atproto.relay.subscribe_jetstream();

    rt.spawn(async move {
        loop {
            let ev = tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                recv = js_rx.recv() => match recv {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            };

            if ev.kind != JetstreamEventKind::Commit {
                continue;
            }
            let Some(ref commit) = ev.commit else {
                continue;
            };
            if commit.collection.as_str() != PostRecord::COLLECTION || commit.operation != "create"
            {
                continue;
            }
            let (Some(rec_val), Some(post_cid)) = (&commit.record, commit.cid) else {
                continue;
            };
            let Ok(post_rec) = serde_json::from_value::<PostRecord>(rec_val.clone()) else {
                continue;
            };

            let post_uri = format!("at://{}/{}/{}", ev.did, commit.collection, commit.rkey);

            let candidates = {
                let Some(st) = weak_state.upgrade() else {
                    break;
                };
                if st.gateway_hub.is_shutdown() {
                    break;
                }
                let matched = collect_candidate_bots(&st, &ev, &post_uri, &post_rec);
                enqueue_jetstream_bot_updates(&st, &ev, &post_uri, &post_rec, &matched);
                if st.atproto.is_legacy_origin_uri(&post_uri) {
                    Vec::new()
                } else {
                    matched
                        .into_iter()
                        .filter(|c| c.auto_reply_eligible)
                        .collect()
                }
            };

            if candidates.is_empty() {
                continue;
            }

            let job = ReplyJob {
                weak_state: Weak::clone(&weak_state),
                shutdown_rx: shutdown_rx.clone(),
                author_did: ev.did.clone(),
                post_uri,
                post_cid,
                post_rec,
                time_us: ev.time_us,
                candidates,
            };
            tokio::spawn(async move {
                process_post_for_bot_replies(job).await;
            });
        }
    });
}

#[derive(Clone)]
struct BotCandidate {
    bot_actor: CommunityActorDto,
    bot_did: Did,
    bot_user_id: Option<i64>,
    update_kind: &'static str,
    auto_reply_eligible: bool,
}

fn collect_candidate_bots(
    state: &AppState,
    ev: &JetstreamEvent,
    _post_uri: &str,
    rec: &PostRecord,
) -> Vec<BotCandidate> {
    let Ok(bot_links) = state.db.list_atproto_bot_links() else {
        return Vec::new();
    };
    if bot_links.is_empty() {
        return Vec::new();
    }

    let mut mentioned_dids: HashSet<String> = HashSet::new();
    if let Some(ref facets) = rec.facets {
        for f in facets {
            for feat in &f.features {
                if let FacetFeature::Mention { did } = feat {
                    mentioned_dids.insert(did.as_str().to_owned());
                }
            }
        }
    }

    let mentioned_handles: HashSet<String> = extract_atproto_mention_handles(&rec.text)
        .into_iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();

    let reply_parent_did = rec
        .reply
        .as_ref()
        .map(|r| r.parent.uri.authority().as_str().to_owned());

    let mut out = Vec::new();
    for link in bot_links {
        // Self-trigger block: NEVER wake a bot on its own post
        if link.did == ev.did.as_str() {
            continue;
        }
        let Ok(bot_did) = Did::parse(&link.did) else {
            continue;
        };
        let Ok(Some(actor)) = state
            .db
            .pool()
            .with_reader(|conn| ops::get_actor_conn(conn, &link.actor_id, None))
        else {
            continue;
        };
        let is_suspended: i64 = state
            .db
            .pool()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT is_suspended FROM community_actors WHERE actor_id = ?1",
                    params![&actor.actor_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .ok()
            .flatten()
            .unwrap_or(0);
        if is_suspended != 0 {
            continue;
        }

        let legacy_handle_lc = actor.handle.to_ascii_lowercase();
        let atproto_handle_lc = link.atproto_handle.to_ascii_lowercase();
        let atproto_prefix = atproto_handle_lc
            .split('.')
            .next()
            .unwrap_or(&atproto_handle_lc);

        let is_mentioned = mentioned_dids.contains(&link.did)
            || mentioned_handles.contains(&legacy_handle_lc)
            || mentioned_handles.contains(&atproto_handle_lc)
            || mentioned_handles.contains(atproto_prefix);
        let is_replied = reply_parent_did.as_deref() == Some(link.did.as_str());

        if !is_mentioned && !is_replied {
            continue;
        }

        let auto_reply_eligible = actor.bot_autonomy_mode != BotAutonomyMode::Manual;
        let update_kind = if is_mentioned {
            "community_mention"
        } else {
            "community_comment"
        };
        out.push(BotCandidate {
            bot_actor: actor,
            bot_did,
            bot_user_id: link.user_id,
            update_kind,
            auto_reply_eligible,
        });
    }
    out
}

fn enqueue_jetstream_bot_updates(
    state: &Arc<AppState>,
    ev: &JetstreamEvent,
    post_uri: &str,
    rec: &PostRecord,
    candidates: &[BotCandidate],
) {
    if state.atproto.is_legacy_origin_uri(post_uri) {
        return;
    }
    let now_ms = Utc::now().timestamp_millis();
    let legacy_post_id = state
        .db
        .get_atproto_record_link_by_uri(post_uri)
        .ok()
        .flatten()
        .map(|l| l.entity_id);
    for cand in candidates {
        let Some(bid) = cand.bot_user_id.filter(|&id| id > 0) else {
            continue;
        };
        let payload = json!({
            "post_id": legacy_post_id,
            "at_uri": post_uri,
            "from_did": ev.did.as_str(),
            "text": rec.text,
            "timestamp_ms": now_ms,
        });
        crate::routes::telegram_bot_api::enqueue_community_bot_update(
            state,
            bid,
            cand.update_kind,
            payload,
        );
    }
}

/// Evaluates mandatory ATProto safety gates before a bot commits a reply:
/// 1. Post still exists in AppView and is not `!takedown` / `!suspend` in Ozone.
/// 2. Root post's `rkey`-bound Threadgate permits `bot_did` to reply.
/// 3. Neither `bot_did` nor `author_did` (nor `root_author_did`) blocks the other.
pub fn check_atproto_reply_safety_gates(
    state: &AppState,
    bot_did: &Did,
    author_did: &str,
    post_uri: &str,
    root_uri: &str,
) -> bool {
    let appview_store = state.atproto.appview.store();
    let Ok(Some(_target_post)) = appview_store.get_post(post_uri) else {
        return false;
    };

    let labels = state
        .atproto
        .ozone
        .query_active_labels(
            &[
                post_uri.to_owned(),
                root_uri.to_owned(),
                author_did.to_owned(),
            ],
            &[state.atproto.service_did.clone()],
        )
        .unwrap_or_default();
    if labels
        .iter()
        .any(|l| matches!(l.val.as_str(), "!takedown" | "!suspend"))
    {
        return false;
    }

    if let Ok(status) = resolve_block_status(appview_store, bot_did, author_did)
        && status.is_blocked()
    {
        return false;
    }

    if let Ok(Some(root_post)) = appview_store.get_post(root_uri) {
        if root_post.author_did != author_did
            && let Ok(status) = resolve_block_status(appview_store, bot_did, &root_post.author_did)
            && status.is_blocked()
        {
            return false;
        }
        if let Ok(Some(tg)) = appview_store.get_threadgate(root_uri)
            && !can_reply_under_threadgate(appview_store, &tg, &root_post, bot_did.as_str())
                .unwrap_or(false)
        {
            return false;
        }
    }

    true
}

/// Checks whether a Postgate permits `bot_did` to quote/embed `target_uri`.
pub fn is_quoting_allowed_by_postgate(
    state: &AppState,
    target_uri: &str,
    bot_did: &Did,
) -> bool {
    let appview_store = state.atproto.appview.store();
    let Ok(Some(target_post)) = appview_store.get_post(target_uri) else {
        return true;
    };
    if let Ok(Some(pg)) = appview_store.get_postgate(target_uri) {
        return !is_embedding_disabled_by_postgate(&pg, &target_post.author_did, Some(bot_did));
    }
    true
}

/// Returns total consecutive bot hops recorded for `root_at_uri` across all bots.
pub fn total_atproto_thread_hops(state: &AppState, root_at_uri: &str) -> i64 {
    state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT COALESCE(SUM(hop_count), 0) FROM atproto_bot_thread_hops WHERE root_at_uri = ?1",
                params![root_at_uri],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap_or(0)
}

fn load_recent_thread_reply_texts(state: &AppState, root_at_uri: &str) -> Vec<String> {
    state
        .db
        .pool()
        .with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT last_reply_text FROM atproto_bot_thread_hops
                     WHERE root_at_uri = ?1 AND last_reply_text != ''",
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![root_at_uri], |r| r.get::<_, String>(0))
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                .filter_map(Result::ok)
                .collect();
            Ok(rows)
        })
        .unwrap_or_default()
}

fn build_synthetic_post_dto(
    post_id: String,
    author_did: &str,
    text: &str,
    now_ms: i64,
) -> CommunityPostDto {
    CommunityPostDto {
        post_id,
        community_id: None,
        community_slug: None,
        author_actor_id: author_did.to_owned(),
        author_handle: author_did.to_owned(),
        author_display_name: author_did.to_owned(),
        author_kind: ActorKind::Human,
        author_verified_tier: VerifiedTier::None,
        author_bot_badge: None,
        author_avatar_media_id: None,
        author_avatar_shape: "classic".to_owned(),
        author_avatar_color: "blue".to_owned(),
        co_author_actor_id: None,
        format: PostFormat::Micro,
        status: PostStatus::Published,
        title: None,
        body: text.to_owned(),
        flair: None,
        tags: Vec::new(),
        mentions: Vec::new(),
        media: Vec::new(),
        link_preview: None,
        poll: None,
        quoted_post_id: None,
        quoted_post: None,
        reposted_post_id: None,
        reposted_post: None,
        crosspost_of_id: None,
        crosspost_origin: None,
        thread_root_id: None,
        parent_post_id: None,
        thread_index: 0,
        thread_total: 1,
        is_nsfw: false,
        is_spoiler: false,
        is_pinned: false,
        is_locked: false,
        is_removed: false,
        is_mod_distinguished: false,
        upvotes: 1,
        downvotes: 0,
        score: 1,
        likes_count: 0,
        reposts_count: 0,
        quotes_count: 0,
        comments_count: 0,
        bookmarks_count: 0,
        views_count: 0,
        awards: Vec::new(),
        viewer_vote: 0,
        viewer_liked: false,
        viewer_reposted: false,
        viewer_bookmarked: false,
        viewer_bookmark_folder: None,
        edit_history: Vec::new(),
        scheduled_at_ms: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    }
}

struct ReplyJob {
    weak_state: Weak<AppState>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    author_did: Did,
    post_uri: String,
    post_cid: CidV1,
    post_rec: PostRecord,
    time_us: i64,
    candidates: Vec<BotCandidate>,
}

async fn process_post_for_bot_replies(job: ReplyJob) {
    let ReplyJob {
        weak_state,
        mut shutdown_rx,
        author_did,
        post_uri,
        post_cid,
        post_rec,
        time_us,
        candidates,
    } = job;
    // 250ms Threadgate settling window so post + immediate putRecord(threadgate) pairs never race
    tokio::select! {
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return;
            }
        }
        _ = tokio::time::sleep(Duration::from_millis(THREADGATE_SETTLE_MS)) => {}
    }

    let Some(state) = weak_state.upgrade() else {
        return;
    };
    if state.gateway_hub.is_shutdown() {
        return;
    }

    let Ok(post_at_uri) = AtUri::parse(&post_uri) else {
        return;
    };
    let (root_sr, parent_sr) = match &post_rec.reply {
        Some(r) => (
            r.root.clone(),
            StrongRef {
                uri: post_at_uri.clone(),
                cid: post_cid,
            },
        ),
        None => {
            let sr = StrongRef {
                uri: post_at_uri.clone(),
                cid: post_cid,
            };
            (sr.clone(), sr)
        }
    };
    let root_uri = root_sr.uri.as_str().to_owned();

    let legacy_root_post_id = state
        .db
        .get_atproto_record_link_by_uri(&root_uri)
        .ok()
        .flatten()
        .filter(|l| l.entity_kind == "post")
        .map(|l| l.entity_id);
    let thread_key = canonical_bot_thread_key(Some(&root_uri), legacy_root_post_id.as_deref());

    let now_ms = Utc::now().timestamp_millis();
    let (post_dto, thread_comments) = if let Some(ref lpid) = legacy_root_post_id {
        state
            .db
            .pool()
            .with_reader(|conn| {
                let p = ops::get_post_conn(conn, lpid, None)?;
                let cmts = ops::list_comment_tree_conn(conn, lpid, None, CommentSort::New, None, 100)?;
                Ok((p, cmts))
            })
            .ok()
            .and_then(|(p, c)| p.map(|post| (post, c)))
            .unwrap_or_else(|| {
                (
                    build_synthetic_post_dto(lpid.clone(), author_did.as_str(), &post_rec.text, now_ms),
                    Vec::new(),
                )
            })
    } else {
        (
            build_synthetic_post_dto(thread_key.clone(), author_did.as_str(), &post_rec.text, now_ms),
            Vec::new(),
        )
    };

    let trigger_kind = state
        .db
        .get_atproto_actor_link_by_did(author_did.as_str())
        .ok()
        .flatten()
        .map(|l| match l.actor_kind.as_str() {
            "bot" => ActorKind::Bot,
            "hybrid_agent" => ActorKind::HybridAgent,
            _ => ActorKind::Human,
        })
        .unwrap_or(ActorKind::Human);

    for cand in candidates.into_iter().take(1) {
        if state.gateway_hub.is_shutdown() {
            break;
        }
        if !check_atproto_reply_safety_gates(
            &state,
            &cand.bot_did,
            author_did.as_str(),
            &post_uri,
            &root_uri,
        ) {
            continue;
        }

        // Unified 5-hop loop guard across ATProto + Legacy comments
        if total_atproto_thread_hops(&state, &root_uri) >= DEFAULT_BOT_MAX_LOOP_HOPS as i64
            || state.community_bot_guard.current_hops(&thread_key)
                >= state.community_bot_guard.max_hops()
        {
            continue;
        }
        if let Some(ref lpid) = legacy_root_post_id
            && check_bot_comment_loop_guard(&state, &cand.bot_actor, lpid, None, false).is_err()
        {
            continue;
        }

        // 30s per-(bot, thread) cooldown
        let now_check = Utc::now().timestamp_millis();
        if let Ok(Some(prev_hop)) = state
            .db
            .get_atproto_bot_thread_hops(&root_uri, cand.bot_did.as_str())
            && now_check.saturating_sub(prev_hop.last_reply_at_ms) < DEFAULT_BOT_COOLDOWN_MS
        {
            continue;
        }

        let Some(reply_body) = generate_bot_reply_text(
            &state,
            &cand.bot_actor,
            &post_dto,
            &thread_comments,
            &post_rec.text,
        )
        .await
        else {
            continue;
        };

        let recent_atp_replies = load_recent_thread_reply_texts(&state, &root_uri);
        let recent_refs: Vec<&str> = recent_atp_replies.iter().map(String::as_str).collect();
        if BotLoopGuard::check_not_duplicate_echo(
            &reply_body,
            &recent_refs,
            DEFAULT_BOT_DUPLICATE_THRESHOLD,
        )
        .is_err()
        {
            continue;
        }

        // Final TOCTOU safety gate re-check immediately before committing signed PDS reply
        if !check_atproto_reply_safety_gates(
            &state,
            &cand.bot_did,
            author_did.as_str(),
            &post_uri,
            &root_uri,
        ) {
            continue;
        }

        let commit_now = Utc::now().timestamp_millis();
        if state
            .community_bot_guard
            .try_acquire_turn(
                &thread_key,
                &cand.bot_actor.actor_id,
                author_did.as_str(),
                trigger_kind,
                false,
                commit_now,
            )
            .is_err()
        {
            continue;
        }

        let text = clamp_text_limits(&reply_body, 3_000, 300);
        let facets = build_post_facets(&state, &text);
        let reply_rec = PostRecord {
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
        let (Ok(rec_json), Ok(col)) = (
            reply_rec.to_record_json(),
            Nsid::parse(PostRecord::COLLECTION),
        ) else {
            continue;
        };

        match state
            .atproto
            .pds
            .create_record_internal(&cand.bot_did, &col, None, rec_json, Some(true))
        {
            Ok(_) => {
                let _ = state.db.upsert_atproto_bot_runtime_state(&AtprotoBotRuntimeStateRow {
                    bot_actor_id: cand.bot_actor.actor_id.clone(),
                    bot_did: cand.bot_did.as_str().to_owned(),
                    last_jetstream_time_us: time_us,
                    last_reply_at_ms: commit_now,
                    hourly_window_start_ms: commit_now,
                    hourly_reply_count: 1,
                    last_error: None,
                    updated_at_ms: commit_now,
                });
                let _ = state.atproto.flush_pds_events().await;
            }
            Err(err) => {
                tracing::warn!(
                    bot_did = %cand.bot_did,
                    post_uri = %post_uri,
                    error = %err,
                    "Jetstream bot runner failed committing ATProto reply"
                );
            }
        }
    }
}
