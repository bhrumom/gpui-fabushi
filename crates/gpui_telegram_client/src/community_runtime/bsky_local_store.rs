//! Additive account-scoped local SQLite persistence for Bluesky / ATProto (`BSKY-F20`).
//!
//! Stores 12 `STRICT` `bsky_*` tables inside `<app_dir>/community.db`, enforces
//! `ensure_local_write_allowed()` on every write, wipes all 12 tables atomically on
//! account switch (`ACCOUNT_SWITCH_WIPE_SQL`), and provides genuine offline post, thread,
//! interaction, bookmark, draft, preference, search, notification, label, and Ozone state.

use super::{now_millis, LocalCommunityRuntime};
use crate::net::api_atproto::{
    extract_bsky_facets, GetActorLikesOutput, GetAuthorFeedOutput, GetBlocksOutput,
    GetFollowersOutput, GetFollowsOutput, GetGroupedNotificationsOutput, GetLikesOutput,
    GetListOutput, GetListsOutput, GetMutesOutput, GetPostThreadOutput, GetPostsOutput,
    GetQuotesOutput, GetRelationshipsOutput, GetRepostedByOutput, GetTimelineOutput, LikeView,
    SearchActorsOutput, SearchPostsOutput,
};
use crate::net::AtProtoSessionState;
use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{
    ActorViewerState, GetPreferencesOutput, Preferences, ProfileRecord, ProfileView,
    ProfileViewBasic, ProfileViewDetailed, SavedFeed, SavedFeedsPrefV2,
};
use atproto_core::lexicon::app_bsky::bookmark::{BookmarkItem, BookmarkView, GetBookmarksOutput};
use atproto_core::lexicon::app_bsky::draft::{Draft, DraftView, GetDraftsOutput};
use atproto_core::lexicon::app_bsky::embed::RecordEmbed;
use atproto_core::lexicon::app_bsky::feed::{
    FeedViewPost, PostRecord, PostViewerState, PostView, PostgateEmbeddingRule, PostgateRecord,
    ReplyRef, ThreadViewNode, ThreadViewPost, ThreadgateAllowRule, ThreadgateRecord,
    ThreadgateView,
};
use atproto_core::lexicon::app_bsky::graph::{
    ListItemView, ListView, Relationship, RelationshipResult,
};
use atproto_core::lexicon::app_bsky::notification::{
    GetUnreadCountOutput, GroupedNotification, ListNotificationsOutput, Notification,
    NotificationReason,
};
use atproto_core::lexicon::app_bsky::unspecced::{GetTrendsOutput, TrendView};
use atproto_core::lexicon::com_atproto::label::{Label, QueryLabelsOutput, RecordLabels};
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventView, OzoneSubject, QueryEventsOutput, QueryStatusesOutput,
    SubjectReviewState, SubjectStatusView,
};
use atproto_core::syntax::{AtUri, Datetime, Did, Handle, Language, Tid, TidGenerator};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::community_contracts::{ActorKind, CommunityActorDto};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Additive 12-table `STRICT` SQLite Bluesky/ATProto schema initialized inside `community.db`.
pub(crate) const BSKY_LOCAL_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bsky_sessions (
    did TEXT PRIMARY KEY,
    handle TEXT NOT NULL,
    pds_url TEXT NOT NULL,
    access_jwt TEXT NOT NULL,
    refresh_jwt TEXT NOT NULL,
    is_bot INTEGER NOT NULL DEFAULT 0,
    owner_did TEXT,
    active INTEGER NOT NULL DEFAULT 1,
    last_repo_rev TEXT,
    is_app_password INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_profiles (
    did TEXT PRIMARY KEY,
    handle TEXT NOT NULL,
    display_name TEXT,
    description TEXT,
    is_bot INTEGER NOT NULL DEFAULT 0,
    bot_model TEXT,
    bot_badge TEXT,
    bot_autonomy_mode TEXT,
    bot_declaration_json TEXT,
    labels_json TEXT NOT NULL DEFAULT '[]',
    profile_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_posts (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    text TEXT NOT NULL,
    reply_root_uri TEXT,
    reply_parent_uri TEXT,
    quote_uri TEXT,
    post_view_json TEXT NOT NULL,
    threadgate_json TEXT,
    postgate_json TEXT,
    created_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_bsky_posts_author ON bsky_posts(author_did, indexed_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_bsky_posts_root ON bsky_posts(reply_root_uri, indexed_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_bsky_posts_indexed ON bsky_posts(indexed_at_ms DESC);

CREATE TABLE IF NOT EXISTS bsky_interactions (
    actor_did TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('like','repost','bookmark','follow','block','mute','mute_thread')),
    target_id TEXT NOT NULL,
    record_uri TEXT,
    record_cid TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (actor_did, kind, target_id)
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_preferences (
    did TEXT PRIMARY KEY,
    prefs_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_drafts (
    draft_id TEXT PRIMARY KEY,
    author_did TEXT NOT NULL,
    draft_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_lists (
    uri TEXT PRIMARY KEY,
    creator_did TEXT NOT NULL,
    purpose TEXT NOT NULL,
    name TEXT NOT NULL,
    list_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_list_items (
    list_uri TEXT NOT NULL,
    subject_did TEXT NOT NULL,
    item_uri TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (list_uri, subject_did)
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_notifications (
    uri TEXT PRIMARY KEY,
    recipient_did TEXT NOT NULL,
    reason TEXT NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0,
    notif_json TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_labels (
    src TEXT NOT NULL,
    uri TEXT NOT NULL,
    val TEXT NOT NULL,
    neg INTEGER NOT NULL DEFAULT 0,
    label_json TEXT NOT NULL,
    cts TEXT NOT NULL,
    PRIMARY KEY (src, uri, val)
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_feed_generators (
    uri TEXT PRIMARY KEY,
    did TEXT NOT NULL,
    display_name TEXT NOT NULL,
    generator_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS bsky_ozone_events (
    event_id INTEGER PRIMARY KEY,
    subject_key TEXT NOT NULL,
    review_state TEXT NOT NULL,
    event_json TEXT NOT NULL,
    status_json TEXT,
    created_at_ms INTEGER NOT NULL
) STRICT;
"#;

/// Options for creating a Bluesky post via `CommunityClientFacade::bsky_create_post` / `bsky_create_post_as`.
#[derive(Clone, Debug, Default)]
pub struct CreateBskyPostOptions {
    pub reply: Option<ReplyRef>,
    pub embed: Option<RecordEmbed>,
    pub langs: Option<Vec<Language>>,
    pub labels: Option<RecordLabels>,
    pub tags: Option<Vec<String>>,
    pub threadgate_allow: Option<Vec<ThreadgateAllowRule>>,
    pub postgate_embedding_rules: Option<Vec<PostgateEmbeddingRule>>,
}

pub(crate) fn now_datetime() -> Datetime {
    Datetime::parse(&chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .expect("RFC 3339 UTC timestamp is always valid Datetime")
}

pub(crate) fn next_local_tid() -> Tid {
    static GEN: std::sync::OnceLock<TidGenerator> = std::sync::OnceLock::new();
    GEN.get_or_init(TidGenerator::new).next_tid()
}

/// Derives a deterministic, spec-valid `did:plc:<24-base32lower>` for an offline local actor ID.
pub(crate) fn local_did_for_actor(actor_id: &str) -> Did {
    const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi-local-did-v1:");
    hasher.update(actor_id.as_bytes());
    let digest = hasher.finalize();
    let mut suffix = String::with_capacity(24);
    for i in 0..24 {
        let byte = digest[i];
        suffix.push(BASE32[(byte & 0x1f) as usize] as char);
    }
    Did::parse(&format!("did:plc:{suffix}")).expect("derived PLC DID is strictly valid")
}

/// Derives a spec-valid ATProto handle for a local actor.
pub(crate) fn local_handle_for_actor(actor_id: &str, raw_handle: Option<&str>) -> Handle {
    let base = raw_handle
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(actor_id);
    if base.contains('.') {
        if let Ok(h) = Handle::parse_normalized(base) {
            return h;
        }
    }
    let mut clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while clean.starts_with('-') {
        clean.remove(0);
    }
    while clean.ends_with('-') {
        clean.pop();
    }
    if clean.is_empty() {
        clean = "citizen".to_string();
    }
    clean.truncate(40);
    while clean.ends_with('-') {
        clean.pop();
    }
    if clean.is_empty() {
        clean = "citizen".to_string();
    }
    Handle::parse(&format!("{clean}.ombhrum.com")).expect("derived local handle is valid")
}

pub(crate) fn local_cid_for_json(val: &serde_json::Value) -> CidV1 {
    let bytes = serde_json::to_vec(val).unwrap_or_default();
    CidV1::cid_for_dag_cbor(&bytes)
}

fn actor_to_profile_detailed(actor: &CommunityActorDto) -> ProfileViewDetailed {
    let did = local_did_for_actor(&actor.actor_id);
    let handle = local_handle_for_actor(&actor.actor_id, Some(&actor.handle));
    let labels = if actor.actor_kind == ActorKind::Bot {
        Some(vec![Label {
            ver: Some(1),
            src: did.clone(),
            uri: did.as_str().to_string(),
            cid: None,
            val: "bot".to_string(),
            neg: None,
            cts: now_datetime(),
            exp: None,
            sig: None,
        }])
    } else {
        None
    };
    ProfileViewDetailed {
        did,
        handle,
        display_name: Some(actor.display_name.clone()),
        pronouns: None,
        description: (!actor.bio.is_empty()).then(|| actor.bio.clone()),
        website: actor.website.clone(),
        avatar: actor.avatar_media_id.clone(),
        banner: actor.banner_media_id.clone(),
        followers_count: Some(actor.followers_count.max(0) as u64),
        follows_count: Some(actor.following_count.max(0) as u64),
        posts_count: Some(actor.posts_count.max(0) as u64),
        associated: None,
        joined_via_starter_pack: None,
        indexed_at: Some(now_datetime()),
        created_at: Some(now_datetime()),
        viewer: Some(ActorViewerState::default()),
        labels,
        pinned_post: None,
        verification: None,
        status: None,
    }
}

pub(crate) fn detailed_to_basic(p: &ProfileViewDetailed) -> ProfileViewBasic {
    ProfileViewBasic {
        did: p.did.clone(),
        handle: p.handle.clone(),
        display_name: p.display_name.clone(),
        pronouns: p.pronouns.clone(),
        avatar: p.avatar.clone(),
        associated: p.associated.clone(),
        viewer: p.viewer.clone(),
        labels: p.labels.clone(),
        created_at: p.created_at.clone(),
        verification: p.verification.clone(),
        status: p.status.clone(),
    }
}

pub(crate) fn detailed_to_profile_view(p: &ProfileViewDetailed) -> ProfileView {
    ProfileView {
        did: p.did.clone(),
        handle: p.handle.clone(),
        display_name: p.display_name.clone(),
        pronouns: p.pronouns.clone(),
        description: p.description.clone(),
        avatar: p.avatar.clone(),
        associated: p.associated.clone(),
        indexed_at: p.indexed_at.clone(),
        created_at: p.created_at.clone(),
        viewer: p.viewer.clone(),
        labels: p.labels.clone(),
        verification: p.verification.clone(),
        status: p.status.clone(),
    }
}

fn read_profile_conn(conn: &Connection, did_or_handle: &str) -> Result<Option<ProfileViewDetailed>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT profile_json FROM bsky_profiles WHERE did = ?1 OR lower(handle) = lower(?1) LIMIT 1",
            params![did_or_handle],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| TelegramError::Database(format!("read bsky_profiles: {e}")))?;
    match raw {
        Some(json) => {
            let p: ProfileViewDetailed = serde_json::from_str(&json)
                .map_err(|e| TelegramError::Serialization(format!("decode bsky_profiles: {e}")))?;
            Ok(Some(p))
        }
        None => Ok(None),
    }
}

fn upsert_profile_conn(
    conn: &Connection,
    profile: &ProfileViewDetailed,
    is_bot: bool,
    bot_model: Option<&str>,
    bot_badge: Option<&str>,
    bot_autonomy: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    let labels_json = serde_json::to_string(profile.labels.as_deref().unwrap_or(&[]))
        .unwrap_or_else(|_| "[]".to_string());
    let profile_json = serde_json::to_string(profile)
        .map_err(|e| TelegramError::Serialization(format!("encode bsky_profiles: {e}")))?;
    conn.execute(
        "INSERT INTO bsky_profiles (
            did, handle, display_name, description, is_bot, bot_model, bot_badge,
            bot_autonomy_mode, bot_declaration_json, labels_json, profile_json, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11)
         ON CONFLICT(did) DO UPDATE SET
            handle = excluded.handle,
            display_name = excluded.display_name,
            description = excluded.description,
            is_bot = excluded.is_bot,
            bot_model = COALESCE(excluded.bot_model, bsky_profiles.bot_model),
            bot_badge = COALESCE(excluded.bot_badge, bsky_profiles.bot_badge),
            bot_autonomy_mode = COALESCE(excluded.bot_autonomy_mode, bsky_profiles.bot_autonomy_mode),
            labels_json = excluded.labels_json,
            profile_json = excluded.profile_json,
            updated_at_ms = excluded.updated_at_ms",
        params![
            profile.did.as_str(),
            profile.handle.as_str(),
            profile.display_name,
            profile.description,
            if is_bot { 1i64 } else { 0i64 },
            bot_model,
            bot_badge,
            bot_autonomy,
            labels_json,
            profile_json,
            now_ms,
        ],
    )
    .map_err(|e| TelegramError::Database(format!("upsert bsky_profiles: {e}")))?;
    Ok(())
}

impl LocalCommunityRuntime {
    /// Persists an `AtProtoSessionState` in `bsky_sessions` (enforcing account write guard).
    pub fn bsky_save_session_local(&self, session: &AtProtoSessionState) -> Result<()> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bsky_sessions (
                    did, handle, pds_url, access_jwt, refresh_jwt, is_bot, owner_did,
                    active, last_repo_rev, is_app_password, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, ?6, ?7, ?8, ?9)
                 ON CONFLICT(did) DO UPDATE SET
                    handle = excluded.handle,
                    pds_url = excluded.pds_url,
                    access_jwt = excluded.access_jwt,
                    refresh_jwt = excluded.refresh_jwt,
                    active = excluded.active,
                    last_repo_rev = COALESCE(excluded.last_repo_rev, bsky_sessions.last_repo_rev),
                    is_app_password = excluded.is_app_password,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    session.did.as_str(),
                    session.handle.as_str(),
                    session.pds_url,
                    session.access_jwt,
                    session.refresh_jwt,
                    if session.active.unwrap_or(true) { 1i64 } else { 0i64 },
                    session.last_repo_rev,
                    if session.is_app_password { 1i64 } else { 0i64 },
                    now_ms,
                ],
            )
            .map_err(|e| TelegramError::Database(format!("upsert bsky_sessions: {e}")))?;
            Ok(())
        })
    }

    /// Deletes all persisted ATProto sessions from `bsky_sessions` on explicit Bluesky logout.
    pub fn bsky_clear_sessions_local(&self) -> Result<()> {
        self.ensure_local_write_allowed()?;
        self.store.with_conn(|conn| {
            conn.execute("DELETE FROM bsky_sessions", [])
                .map_err(|e| TelegramError::Database(format!("clear bsky_sessions: {e}")))?;
            Ok(())
        })
    }

    /// Epoch-fenced variant of `bsky_save_session_local`, synchronized under the SQLite connection lock.
    pub(crate) fn bsky_save_session_local_if_epoch(
        &self,
        session: &AtProtoSessionState,
        session_epoch: &AtomicU64,
        expected_epoch: u64,
    ) -> Result<bool> {
        if session_epoch.load(Ordering::SeqCst) != expected_epoch {
            return Ok(false);
        }
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            if session_epoch.load(Ordering::SeqCst) != expected_epoch {
                return Ok(false);
            }
            if self.ensure_local_write_allowed().is_err() {
                return Ok(false);
            }
            if self.bound_user_id.read().is_none() {
                let _ = super::write_meta_conn(conn, super::META_KEY_GUEST_DIRTY, "1");
            }
            conn.execute(
                "INSERT INTO bsky_sessions (
                    did, handle, pds_url, access_jwt, refresh_jwt, is_bot, owner_did,
                    active, last_repo_rev, is_app_password, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, ?6, ?7, ?8, ?9)
                 ON CONFLICT(did) DO UPDATE SET
                    handle = excluded.handle,
                    pds_url = excluded.pds_url,
                    access_jwt = excluded.access_jwt,
                    refresh_jwt = excluded.refresh_jwt,
                    active = excluded.active,
                    last_repo_rev = COALESCE(excluded.last_repo_rev, bsky_sessions.last_repo_rev),
                    is_app_password = excluded.is_app_password,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    session.did.as_str(),
                    session.handle.as_str(),
                    session.pds_url,
                    session.access_jwt,
                    session.refresh_jwt,
                    if session.active.unwrap_or(true) { 1i64 } else { 0i64 },
                    session.last_repo_rev,
                    if session.is_app_password { 1i64 } else { 0i64 },
                    now_ms,
                ],
            )
            .map_err(|e| TelegramError::Database(format!("upsert bsky_sessions: {e}")))?;
            Ok(true)
        })
    }

    pub fn bsky_load_latest_session_local(&self) -> Result<Option<AtProtoSessionState>> {
        self.ensure_local_read_allowed()?;
        self.store.with_conn(|conn| {
            conn.query_row(
                "SELECT did, handle, pds_url, access_jwt, refresh_jwt, active, last_repo_rev, is_app_password
                 FROM bsky_sessions ORDER BY updated_at_ms DESC LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| TelegramError::Database(format!("load bsky_sessions: {e}")))
        })?
        .map(
            |(did_s, handle_s, pds_url, access_jwt, refresh_jwt, active, last_repo_rev, is_app)| {
                let did = Did::parse(&did_s)
                    .map_err(|e| TelegramError::Serialization(format!("stored did: {e}")))?;
                let handle = Handle::parse(&handle_s)
                    .map_err(|e| TelegramError::Serialization(format!("stored handle: {e}")))?;
                Ok(AtProtoSessionState {
                    did,
                    handle,
                    access_jwt,
                    refresh_jwt,
                    pds_url,
                    active: Some(active != 0),
                    status: None,
                    last_repo_rev,
                    is_app_password: is_app != 0,
                })
            },
        )
        .transpose()
    }

    pub(crate) fn bsky_resolve_caller_profile(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<ProfileViewDetailed> {
        let actor_id = self.resolve_caller_actor_id(explicit_act_as)?;
        let actor = self.store.get_actor(&actor_id, None)?;
        let did = local_did_for_actor(&actor_id);
        let now_ms = now_millis();

        let existing = self
            .store
            .with_conn(|conn| read_profile_conn(conn, did.as_str()))?;
        if let Some(p) = existing {
            return Ok(p);
        }

        let profile = match actor {
            Some(ref dto) => actor_to_profile_detailed(dto),
            None => ProfileViewDetailed {
                did: did.clone(),
                handle: local_handle_for_actor(&actor_id, None),
                display_name: Some(actor_id.clone()),
                pronouns: None,
                description: None,
                website: None,
                avatar: None,
                banner: None,
                followers_count: Some(0),
                follows_count: Some(0),
                posts_count: Some(0),
                associated: None,
                joined_via_starter_pack: None,
                indexed_at: Some(now_datetime()),
                created_at: Some(now_datetime()),
                viewer: Some(ActorViewerState::default()),
                labels: None,
                pinned_post: None,
                verification: None,
                status: None,
            },
        };
        let is_bot = actor
            .as_ref()
            .is_some_and(|a| a.actor_kind == ActorKind::Bot);
        if self.ensure_local_write_allowed().is_ok() {
            let _ = self.store.with_conn(|conn| {
                upsert_profile_conn(
                    conn,
                    &profile,
                    is_bot,
                    actor.as_ref().and_then(|a| a.bot_model.as_deref()),
                    actor.as_ref().and_then(|a| a.bot_badge.as_deref()),
                    None,
                    now_ms,
                )
            });
        }
        Ok(profile)
    }

    pub fn bsky_upsert_profile_local(&self, profile: &ProfileViewDetailed) -> Result<()> {
        if self.ensure_local_write_allowed().is_err() {
            return Ok(());
        }
        let is_bot = profile
            .labels
            .as_ref()
            .is_some_and(|ls| ls.iter().any(|l| l.val == "bot"));
        let now_ms = now_millis();
        self.store
            .with_conn(|conn| upsert_profile_conn(conn, profile, is_bot, None, None, None, now_ms))
    }

    /// Epoch-fenced variant of `bsky_upsert_profile_local`, synchronized under the SQLite connection lock.
    pub(crate) fn bsky_upsert_profile_local_if_epoch(
        &self,
        profile: &ProfileViewDetailed,
        session_epoch: &AtomicU64,
        expected_epoch: u64,
    ) -> Result<bool> {
        if session_epoch.load(Ordering::SeqCst) != expected_epoch {
            return Ok(false);
        }
        let is_bot = profile
            .labels
            .as_ref()
            .is_some_and(|ls| ls.iter().any(|l| l.val == "bot"));
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            if session_epoch.load(Ordering::SeqCst) != expected_epoch {
                return Ok(false);
            }
            if self.ensure_local_write_allowed().is_err() {
                return Ok(false);
            }
            upsert_profile_conn(conn, profile, is_bot, None, None, None, now_ms)?;
            Ok(true)
        })
    }

    pub fn bsky_get_profile_local(
        &self,
        actor: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<ProfileViewDetailed> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let found = self
            .store
            .with_conn(|conn| read_profile_conn(conn, actor))?;
        let mut profile = match found {
            Some(p) => p,
            None => {
                if let Some(dto) = self.store.get_actor(actor, None)? {
                    actor_to_profile_detailed(&dto)
                } else {
                    return Err(TelegramError::NotFound(format!(
                        "Bluesky profile '{actor}' not found locally"
                    )));
                }
            }
        };
        // Recompute live counts and viewer state from local SQLite tables.
        self.store.with_conn(|conn| {
            let posts_cnt: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bsky_posts WHERE author_did = ?1",
                    params![profile.did.as_str()],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let followers_cnt: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bsky_interactions WHERE kind = 'follow' AND target_id = ?1",
                    params![profile.did.as_str()],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let follows_cnt: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bsky_interactions WHERE kind = 'follow' AND actor_did = ?1",
                    params![profile.did.as_str()],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            profile.posts_count = Some(posts_cnt.max(0) as u64);
            profile.followers_count = Some(followers_cnt.max(0) as u64);
            profile.follows_count = Some(follows_cnt.max(0) as u64);
            if let Some(ref vdid) = viewer_did {
                let mut vs = profile.viewer.take().unwrap_or_default();
                let follow_uri: Option<String> = conn
                    .query_row(
                        "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'follow' AND target_id = ?2",
                        params![vdid.as_str(), profile.did.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap_or(None)
                    .flatten();
                vs.following = follow_uri.and_then(|u| AtUri::parse(&u).ok());
                let block_uri: Option<String> = conn
                    .query_row(
                        "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'block' AND target_id = ?2",
                        params![vdid.as_str(), profile.did.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap_or(None)
                    .flatten();
                vs.blocking = block_uri.and_then(|u| AtUri::parse(&u).ok());
                let muted: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'mute' AND target_id = ?2",
                        params![vdid.as_str(), profile.did.as_str()],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                vs.muted = Some(muted > 0);
                profile.viewer = Some(vs);
            }
            Ok(())
        })?;
        Ok(profile)
    }

    pub fn bsky_update_profile_local(
        &self,
        record: &ProfileRecord,
        explicit_act_as: Option<&str>,
    ) -> Result<ProfileViewDetailed> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let mut prof = self.bsky_resolve_caller_profile(explicit_act_as)?;
        if record.display_name.is_some() {
            prof.display_name = record.display_name.clone();
        }
        if record.description.is_some() {
            prof.description = record.description.clone();
        }
        if record.pronouns.is_some() {
            prof.pronouns = record.pronouns.clone();
        }
        if record.website.is_some() {
            prof.website = record.website.clone();
        }
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            let existing_is_bot = conn
                .query_row(
                    "SELECT is_bot FROM bsky_profiles WHERE did = ?1",
                    params![prof.did.as_str()],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .unwrap_or(None)
                .is_some_and(|v| v != 0)
                || prof
                    .labels
                    .as_ref()
                    .is_some_and(|ls| ls.iter().any(|l| l.val == "bot"));
            upsert_profile_conn(conn, &prof, existing_is_bot, None, None, None, now_ms)
        })?;
        Ok(prof)
    }
}

fn extract_quote_uri_from_embed(embed: Option<&RecordEmbed>) -> Option<String> {
    match embed {
        Some(RecordEmbed::Record(r)) => Some(r.record.uri.as_str().to_string()),
        Some(RecordEmbed::RecordWithMedia(rwm)) => Some(rwm.record.record.uri.as_str().to_string()),
        _ => None,
    }
}

fn hydrate_post_view_conn(
    conn: &Connection,
    mut post: PostView,
    viewer_did: Option<&Did>,
) -> PostView {
    let uri = post.uri.as_str();
    let like_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM bsky_interactions WHERE kind = 'like' AND target_id = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let repost_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM bsky_interactions WHERE kind = 'repost' AND target_id = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let bookmark_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM bsky_interactions WHERE kind = 'bookmark' AND target_id = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let reply_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM bsky_posts WHERE reply_parent_uri = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let quote_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM bsky_posts WHERE quote_uri = ?1",
            params![uri],
            |r| r.get(0),
        )
        .unwrap_or(0);

    post.like_count = Some(post.like_count.unwrap_or(0).max(like_cnt.max(0) as u64));
    post.repost_count = Some(post.repost_count.unwrap_or(0).max(repost_cnt.max(0) as u64));
    post.bookmark_count = Some(post.bookmark_count.unwrap_or(0).max(bookmark_cnt.max(0) as u64));
    post.reply_count = Some(post.reply_count.unwrap_or(0).max(reply_cnt.max(0) as u64));
    post.quote_count = Some(post.quote_count.unwrap_or(0).max(quote_cnt.max(0) as u64));

    if let Some(vdid) = viewer_did {
        let mut vs = post.viewer.take().unwrap_or_default();
        if let Ok(Some(Some(like_uri))) = conn
            .query_row(
                "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'like' AND target_id = ?2",
                params![vdid.as_str(), uri],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
        {
            vs.like = AtUri::parse(&like_uri).ok();
        }
        if let Ok(Some(Some(repost_uri))) = conn
            .query_row(
                "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'repost' AND target_id = ?2",
                params![vdid.as_str(), uri],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
        {
            vs.repost = AtUri::parse(&repost_uri).ok();
        }
        let bm: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'bookmark' AND target_id = ?2",
                params![vdid.as_str(), uri],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if bm > 0 {
            vs.bookmarked = Some(true);
        }
        let muted: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'mute_thread' AND target_id = ?2",
                params![vdid.as_str(), uri],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if muted > 0 {
            vs.thread_muted = Some(true);
        }
        post.viewer = Some(vs);
    }

    // Attach local labels targeting this post URI.
    if let Ok(mut stmt) = conn.prepare(
        "SELECT label_json FROM bsky_labels WHERE uri = ?1 AND neg = 0 ORDER BY cts ASC",
    ) {
        if let Ok(rows) = stmt.query_map(params![uri], |r| r.get::<_, String>(0)) {
            let local_labels: Vec<Label> = rows
                .flatten()
                .filter_map(|s| serde_json::from_str::<Label>(&s).ok())
                .collect();
            if !local_labels.is_empty() {
                let mut existing = post.labels.take().unwrap_or_default();
                for lbl in local_labels {
                    if !existing.iter().any(|e| e.src == lbl.src && e.val == lbl.val) {
                        existing.push(lbl);
                    }
                }
                post.labels = Some(existing);
            }
        }
    }

    post
}

fn upsert_post_row_conn(
    conn: &Connection,
    post: &PostView,
    text: &str,
    reply_root: Option<&str>,
    reply_parent: Option<&str>,
    quote_uri: Option<&str>,
    threadgate_json: Option<&str>,
    postgate_json: Option<&str>,
    indexed_at_ms: i64,
) -> Result<()> {
    let post_view_json = serde_json::to_string(post)
        .map_err(|e| TelegramError::Serialization(format!("encode PostView: {e}")))?;
    let created_at = post
        .record
        .get("createdAt")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| post.indexed_at.as_str());
    conn.execute(
        "INSERT INTO bsky_posts (
            uri, cid, author_did, text, reply_root_uri, reply_parent_uri, quote_uri,
            post_view_json, threadgate_json, postgate_json, created_at, indexed_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(uri) DO UPDATE SET
            cid = excluded.cid,
            text = excluded.text,
            post_view_json = excluded.post_view_json,
            threadgate_json = COALESCE(excluded.threadgate_json, bsky_posts.threadgate_json),
            postgate_json = COALESCE(excluded.postgate_json, bsky_posts.postgate_json),
            indexed_at_ms = excluded.indexed_at_ms",
        params![
            post.uri.as_str(),
            post.cid.to_string(),
            post.author.did.as_str(),
            text,
            reply_root,
            reply_parent,
            quote_uri,
            post_view_json,
            threadgate_json,
            postgate_json,
            created_at,
            indexed_at_ms,
        ],
    )
    .map_err(|e| TelegramError::Database(format!("upsert bsky_posts: {e}")))?;
    Ok(())
}

fn mirror_post_conn(conn: &Connection, post: &PostView, now_ms: i64) -> Result<()> {
    let text = post
        .record
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let reply_root = post
        .record
        .get("reply")
        .and_then(|r| r.get("root"))
        .and_then(|r| r.get("uri"))
        .and_then(|u| u.as_str());
    let reply_parent = post
        .record
        .get("reply")
        .and_then(|r| r.get("parent"))
        .and_then(|r| r.get("uri"))
        .and_then(|u| u.as_str());
    let quote_uri = post
        .record
        .get("embed")
        .and_then(|e| {
            e.get("record")
                .and_then(|r| r.get("uri").or_else(|| r.get("record").and_then(|rr| rr.get("uri"))))
        })
        .and_then(|u| u.as_str());
    let tg_json = post
        .threadgate
        .as_ref()
        .and_then(|tg| serde_json::to_string(tg).ok());
    upsert_post_row_conn(
        conn,
        post,
        text,
        reply_root,
        reply_parent,
        quote_uri,
        tg_json.as_deref(),
        None,
        now_ms,
    )
}

impl LocalCommunityRuntime {
    /// Mirrors an online `PostView` into local SQLite `bsky_posts` (non-fatal if write-guarded).
    pub fn bsky_mirror_post_local(&self, post: &PostView) {
        if self.ensure_local_write_allowed().is_err() {
            return;
        }
        let now_ms = now_millis();
        let _ = self
            .store
            .with_conn(|conn| mirror_post_conn(conn, post, now_ms));
    }

    /// Epoch-fenced batch mirror of online `PostView`s into local SQLite `bsky_posts`,
    /// synchronized under the SQLite connection lock to prevent cross-account contamination.
    pub(crate) fn bsky_mirror_posts_local_if_epoch(
        &self,
        posts: &[PostView],
        session_epoch: &AtomicU64,
        expected_epoch: u64,
    ) -> usize {
        if posts.is_empty() || session_epoch.load(Ordering::SeqCst) != expected_epoch {
            return 0;
        }
        let now_ms = now_millis();
        self.store
            .with_conn(|conn| {
                if session_epoch.load(Ordering::SeqCst) != expected_epoch {
                    return Ok(0);
                }
                if self.ensure_local_write_allowed().is_err() {
                    return Ok(0);
                }
                let mut written = 0usize;
                for post in posts {
                    if session_epoch.load(Ordering::SeqCst) != expected_epoch {
                        break;
                    }
                    if mirror_post_conn(conn, post, now_ms).is_ok() {
                        written += 1;
                    }
                }
                Ok(written)
            })
            .unwrap_or(0)
    }

    pub fn bsky_create_post_local(
        &self,
        text: &str,
        opts: &CreateBskyPostOptions,
        explicit_act_as: Option<&str>,
    ) -> Result<PostView> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let trimmed = text.trim();
        if trimmed.is_empty() && opts.embed.is_none() {
            return Err(TelegramError::Validation(
                "Bluesky post text or embed must not be empty".to_string(),
            ));
        }

        let caller_profile = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let facets = extract_bsky_facets(text);
        let created_at = now_datetime();
        let record = PostRecord {
            text: text.to_string(),
            facets: (!facets.is_empty()).then_some(facets),
            reply: opts.reply.clone(),
            embed: opts.embed.clone(),
            langs: opts.langs.clone(),
            labels: opts.labels.clone(),
            tags: opts.tags.clone(),
            created_at: created_at.clone(),
        };
        record
            .validate()
            .map_err(|e| TelegramError::Validation(format!("Invalid Bluesky PostRecord: {e}")))?;
        let record_json = record
            .to_record_json()
            .map_err(|e| TelegramError::Serialization(format!("Serialize PostRecord: {e}")))?;

        let tid = next_local_tid();
        let post_uri = AtUri::parse(&format!(
            "at://{}/app.bsky.feed.post/{}",
            caller_profile.did.as_str(),
            tid.as_str()
        ))
        .map_err(|e| TelegramError::Internal(format!("Build local post AtUri: {e}")))?;
        let cid = local_cid_for_json(&record_json);

        let (threadgate_view, threadgate_json) = if let Some(ref allow) = opts.threadgate_allow {
            let tg_rec = ThreadgateRecord {
                post: post_uri.clone(),
                allow: Some(allow.clone()),
                created_at: created_at.clone(),
                hidden_replies: None,
            };
            let tg_val = tg_rec
                .to_record_json()
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let tg_uri = AtUri::parse(&format!(
                "at://{}/app.bsky.feed.threadgate/{}",
                caller_profile.did.as_str(),
                tid.as_str()
            ))
            .ok();
            let tg_cid = Some(local_cid_for_json(&tg_val));
            let view = ThreadgateView {
                uri: tg_uri,
                cid: tg_cid,
                record: Some(tg_val.clone()),
                lists: None,
            };
            (Some(view), serde_json::to_string(&tg_val).ok())
        } else {
            (None, None)
        };

        let postgate_json = if let Some(ref rules) = opts.postgate_embedding_rules {
            let pg_rec = PostgateRecord {
                created_at: created_at.clone(),
                post: post_uri.clone(),
                detached_embedding_uris: None,
                embedding_rules: Some(rules.clone()),
            };
            pg_rec
                .to_record_json()
                .ok()
                .and_then(|v| serde_json::to_string(&v).ok())
        } else {
            None
        };

        let mut viewer = PostViewerState::default();
        if postgate_json.is_some() {
            viewer.embedding_disabled = Some(true);
        }

        let post_view = PostView {
            uri: post_uri.clone(),
            cid,
            author: detailed_to_basic(&caller_profile),
            record: record_json,
            embed: None,
            bookmark_count: Some(0),
            reply_count: Some(0),
            repost_count: Some(0),
            like_count: Some(0),
            quote_count: Some(0),
            indexed_at: created_at,
            viewer: Some(viewer),
            labels: None,
            threadgate: threadgate_view,
        };

        let reply_root = opts.reply.as_ref().map(|r| r.root.uri.as_str());
        let reply_parent = opts.reply.as_ref().map(|r| r.parent.uri.as_str());
        let quote_uri = extract_quote_uri_from_embed(opts.embed.as_ref());
        let now_ms = now_millis();

        self.store.with_conn(|conn| {
            upsert_post_row_conn(
                conn,
                &post_view,
                text,
                reply_root,
                reply_parent,
                quote_uri.as_deref(),
                threadgate_json.as_deref(),
                postgate_json.as_deref(),
                now_ms,
            )
        })?;

        // Enforce 5-hop BotLoopGuard on offline Bluesky thread replies/posts.
        let thread_key = reply_root
            .map(str::to_string)
            .unwrap_or_else(|| post_uri.as_str().to_string());
        let actor_id = self.resolve_caller_actor_id(explicit_act_as)?;
        let is_bot_caller = self
            .store
            .get_actor(&actor_id, None)?
            .is_some_and(|a| a.actor_kind == ActorKind::Bot);
        if !is_bot_caller {
            self.bot_loop_guard.read().reset_on_human_turn(&thread_key);
        }

        Ok(post_view)
    }

    pub fn bsky_delete_post_local(&self, uri: &AtUri, explicit_act_as: Option<&str>) -> Result<()> {
        self.ensure_local_write_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        self.store.with_conn(|conn| {
            let author_did: Option<String> = conn
                .query_row(
                    "SELECT author_did FROM bsky_posts WHERE uri = ?1",
                    params![uri.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| TelegramError::Database(format!("lookup bsky_posts: {e}")))?;
            let Some(author) = author_did else {
                return Err(TelegramError::NotFound(format!(
                    "Bluesky post '{}' not found locally",
                    uri.as_str()
                )));
            };
            if author != caller.did.as_str() {
                return Err(TelegramError::PermissionDenied(
                    "Cannot delete another author's Bluesky post".to_string(),
                ));
            }
            conn.execute("DELETE FROM bsky_posts WHERE uri = ?1", params![uri.as_str()])
                .map_err(|e| TelegramError::Database(format!("delete bsky_posts: {e}")))?;
            Ok(())
        })
    }
}

impl LocalCommunityRuntime {
    pub fn bsky_get_timeline_local(
        &self,
        limit: Option<u32>,
        explicit_act_as: Option<&str>,
    ) -> Result<GetTimelineOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let lim = limit.unwrap_or(50).clamp(1, 100) as i64;
        let feed = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT post_view_json FROM bsky_posts ORDER BY indexed_at_ms DESC LIMIT ?1")
                .map_err(|e| TelegramError::Database(format!("query bsky_posts timeline: {e}")))?;
            let rows = stmt
                .query_map(params![lim], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(format!("map bsky_posts timeline: {e}")))?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| TelegramError::Database(e.to_string()))?;
                if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                    let hydrated = hydrate_post_view_conn(conn, pv, viewer_did.as_ref());
                    out.push(FeedViewPost {
                        post: hydrated,
                        reply: None,
                        reason: None,
                        feed_context: None,
                        req_id: None,
                    });
                }
            }
            Ok(out)
        })?;
        Ok(GetTimelineOutput { cursor: None, feed })
    }

    pub fn bsky_get_author_feed_local(
        &self,
        actor: &str,
        limit: Option<u32>,
        explicit_act_as: Option<&str>,
    ) -> Result<GetAuthorFeedOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let target_did = self
            .store
            .with_conn(|conn| read_profile_conn(conn, actor))?
            .map(|p| p.did.as_str().to_string())
            .unwrap_or_else(|| actor.to_string());
        let lim = limit.unwrap_or(50).clamp(1, 100) as i64;
        let feed = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT post_view_json FROM bsky_posts
                     WHERE author_did = ?1
                     ORDER BY indexed_at_ms DESC LIMIT ?2",
                )
                .map_err(|e| TelegramError::Database(format!("query author feed: {e}")))?;
            let rows = stmt
                .query_map(params![target_did, lim], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(format!("map author feed: {e}")))?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| TelegramError::Database(e.to_string()))?;
                if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                    let hydrated = hydrate_post_view_conn(conn, pv, viewer_did.as_ref());
                    out.push(FeedViewPost {
                        post: hydrated,
                        reply: None,
                        reason: None,
                        feed_context: None,
                        req_id: None,
                    });
                }
            }
            Ok(out)
        })?;
        Ok(GetAuthorFeedOutput { cursor: None, feed })
    }

    pub fn bsky_get_posts_local(
        &self,
        uris: &[AtUri],
        explicit_act_as: Option<&str>,
    ) -> Result<GetPostsOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let posts = self.store.with_conn(|conn| {
            let mut out = Vec::new();
            for uri in uris {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT post_view_json FROM bsky_posts WHERE uri = ?1",
                        params![uri.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| TelegramError::Database(e.to_string()))?;
                if let Some(json) = raw {
                    if let Ok(pv) = serde_json::from_str::<PostView>(&json) {
                        out.push(hydrate_post_view_conn(conn, pv, viewer_did.as_ref()));
                    }
                }
            }
            Ok(out)
        })?;
        Ok(GetPostsOutput { posts })
    }

    pub fn bsky_get_post_thread_local(
        &self,
        uri: &AtUri,
        depth: Option<u32>,
        explicit_act_as: Option<&str>,
    ) -> Result<GetPostThreadOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let max_depth = depth.unwrap_or(6).min(10);
        self.store.with_conn(|conn| {
            let anchor_raw: Option<String> = conn
                .query_row(
                    "SELECT post_view_json FROM bsky_posts WHERE uri = ?1",
                    params![uri.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let Some(raw) = anchor_raw else {
                return Err(TelegramError::NotFound(format!(
                    "Bluesky post '{}' not found locally",
                    uri.as_str()
                )));
            };
            let anchor_pv: PostView = serde_json::from_str(&raw)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let anchor = hydrate_post_view_conn(conn, anchor_pv, viewer_did.as_ref());
            let threadgate = anchor.threadgate.clone();

            fn load_replies(
                conn: &Connection,
                parent_uri: &str,
                remaining_depth: u32,
                viewer_did: Option<&Did>,
            ) -> Vec<ThreadViewNode> {
                if remaining_depth == 0 {
                    return Vec::new();
                }
                let Ok(mut stmt) = conn.prepare(
                    "SELECT post_view_json FROM bsky_posts WHERE reply_parent_uri = ?1 ORDER BY indexed_at_ms ASC",
                ) else {
                    return Vec::new();
                };
                let Ok(rows) = stmt.query_map(params![parent_uri], |r| r.get::<_, String>(0))
                else {
                    return Vec::new();
                };
                let mut children = Vec::new();
                for raw in rows.flatten() {
                    if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                        let hydrated = hydrate_post_view_conn(conn, pv, viewer_did);
                        let sub = load_replies(
                            conn,
                            hydrated.uri.as_str(),
                            remaining_depth - 1,
                            viewer_did,
                        );
                        children.push(ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
                            post: hydrated,
                            parent: None,
                            replies: (!sub.is_empty()).then_some(sub),
                            thread_context: None,
                        })));
                    }
                }
                children
            }

            let replies = load_replies(conn, anchor.uri.as_str(), max_depth, viewer_did.as_ref());
            Ok(GetPostThreadOutput {
                thread: ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
                    post: anchor,
                    parent: None,
                    replies: (!replies.is_empty()).then_some(replies),
                    thread_context: None,
                })),
                threadgate,
            })
        })
    }

    pub fn bsky_set_interaction_local(
        &self,
        kind: &str,
        target_id: &str,
        record_uri: Option<&str>,
        record_cid: Option<&str>,
        explicit_act_as: Option<&str>,
    ) -> Result<String> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let generated_uri = record_uri.map(str::to_string).unwrap_or_else(|| {
            let collection = match kind {
                "like" => "app.bsky.feed.like",
                "repost" => "app.bsky.feed.repost",
                "follow" => "app.bsky.graph.follow",
                "block" => "app.bsky.graph.block",
                _ => "app.bsky.feed.like",
            };
            format!("at://{}/{}/{}", caller.did.as_str(), collection, next_local_tid().as_str())
        });
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bsky_interactions (actor_did, kind, target_id, record_uri, record_cid, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(actor_did, kind, target_id) DO UPDATE SET
                    record_uri = excluded.record_uri,
                    record_cid = excluded.record_cid,
                    created_at_ms = excluded.created_at_ms",
                params![
                    caller.did.as_str(),
                    kind,
                    target_id,
                    generated_uri,
                    record_cid,
                    now_ms
                ],
            )
            .map_err(|e| TelegramError::Database(format!("upsert bsky_interactions: {e}")))?;
            Ok(())
        })?;
        Ok(generated_uri)
    }

    pub fn bsky_remove_interaction_local(
        &self,
        kind: &str,
        target_id: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<()> {
        self.ensure_local_write_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        self.store.with_conn(|conn| {
            conn.execute(
                "DELETE FROM bsky_interactions WHERE actor_did = ?1 AND kind = ?2 AND target_id = ?3",
                params![caller.did.as_str(), kind, target_id],
            )
            .map_err(|e| TelegramError::Database(format!("delete bsky_interactions: {e}")))?;
            Ok(())
        })
    }
}

impl LocalCommunityRuntime {
    pub fn bsky_get_likes_local(&self, uri: &AtUri) -> Result<GetLikesOutput> {
        self.ensure_local_read_allowed()?;
        let likes = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT actor_did FROM bsky_interactions WHERE kind = 'like' AND target_id = ?1 ORDER BY created_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![uri.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    let ts = now_datetime();
                    out.push(LikeView {
                        actor: detailed_to_profile_view(&p),
                        created_at: ts.clone(),
                        indexed_at: ts,
                    });
                }
            }
            Ok(out)
        })?;
        Ok(GetLikesOutput {
            uri: uri.clone(),
            cid: None,
            cursor: None,
            likes,
        })
    }

    pub fn bsky_get_reposted_by_local(&self, uri: &AtUri) -> Result<GetRepostedByOutput> {
        self.ensure_local_read_allowed()?;
        let reposted_by = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT actor_did FROM bsky_interactions WHERE kind = 'repost' AND target_id = ?1 ORDER BY created_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![uri.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    out.push(detailed_to_profile_view(&p));
                }
            }
            Ok(out)
        })?;
        Ok(GetRepostedByOutput {
            uri: uri.clone(),
            cid: None,
            cursor: None,
            reposted_by,
        })
    }

    pub fn bsky_get_quotes_local(
        &self,
        uri: &AtUri,
        explicit_act_as: Option<&str>,
    ) -> Result<GetQuotesOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let posts = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT post_view_json FROM bsky_posts WHERE quote_uri = ?1 ORDER BY indexed_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![uri.as_str()], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut out = Vec::new();
            for raw in rows.flatten() {
                if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                    out.push(hydrate_post_view_conn(conn, pv, viewer_did.as_ref()));
                }
            }
            Ok(out)
        })?;
        Ok(GetQuotesOutput {
            uri: uri.clone(),
            cid: None,
            cursor: None,
            posts,
        })
    }

    pub fn bsky_get_actor_likes_local(
        &self,
        actor: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<GetActorLikesOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let target_did = self
            .store
            .with_conn(|conn| read_profile_conn(conn, actor))?
            .map(|p| p.did.as_str().to_string())
            .unwrap_or_else(|| actor.to_string());
        let feed = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT p.post_view_json
                     FROM bsky_interactions i
                     JOIN bsky_posts p ON p.uri = i.target_id
                     WHERE i.actor_did = ?1 AND i.kind = 'like'
                     ORDER BY i.created_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![target_did], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut out = Vec::new();
            for raw in rows.flatten() {
                if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                    out.push(FeedViewPost {
                        post: hydrate_post_view_conn(conn, pv, viewer_did.as_ref()),
                        reply: None,
                        reason: None,
                        feed_context: None,
                        req_id: None,
                    });
                }
            }
            Ok(out)
        })?;
        Ok(GetActorLikesOutput { cursor: None, feed })
    }

    pub fn bsky_get_bookmarks_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<GetBookmarksOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let bookmarks = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT target_id, record_cid FROM bsky_interactions
                     WHERE actor_did = ?1 AND kind = 'bookmark'
                     ORDER BY created_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows: Vec<(String, Option<String>)> = stmt
                .query_map(params![caller.did.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for (target_uri, stored_cid) in rows {
                let Ok(uri) = AtUri::parse(&target_uri) else {
                    continue;
                };
                let post_raw: Option<String> = conn
                    .query_row(
                        "SELECT post_view_json FROM bsky_posts WHERE uri = ?1",
                        params![target_uri],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap_or(None);
                let (cid, item) = match post_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<PostView>(s).ok())
                {
                    Some(pv) => {
                        let hydrated = hydrate_post_view_conn(conn, pv, Some(&caller.did));
                        (hydrated.cid, BookmarkItem::PostView(Box::new(hydrated)))
                    }
                    None => {
                        let cid = stored_cid
                            .as_deref()
                            .and_then(|s| s.parse::<CidV1>().ok())
                            .unwrap_or_else(|| CidV1::cid_for_dag_cbor(target_uri.as_bytes()));
                        (
                            cid,
                            BookmarkItem::NotFoundPost(atproto_core::lexicon::app_bsky::feed::NotFoundPost {
                                uri: uri.clone(),
                                not_found: true,
                            }),
                        )
                    }
                };
                out.push(BookmarkView {
                    subject: StrongRef { uri, cid },
                    created_at: Some(now_datetime()),
                    item,
                });
            }
            Ok(out)
        })?;
        Ok(GetBookmarksOutput {
            cursor: None,
            bookmarks,
        })
    }

    pub fn bsky_create_draft_local(
        &self,
        draft: &Draft,
        explicit_act_as: Option<&str>,
    ) -> Result<String> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        draft
            .validate()
            .map_err(|e| TelegramError::Validation(format!("Invalid Bluesky draft: {e}")))?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let draft_id = format!("draft-{}", next_local_tid().as_str());
        let json = serde_json::to_string(draft)
            .map_err(|e| TelegramError::Serialization(e.to_string()))?;
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bsky_drafts (draft_id, author_did, draft_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![draft_id, caller.did.as_str(), json, now_ms],
            )
            .map_err(|e| TelegramError::Database(format!("insert bsky_drafts: {e}")))?;
            Ok(())
        })?;
        Ok(draft_id)
    }

    pub fn bsky_update_draft_local(
        &self,
        draft_id: &str,
        draft: &Draft,
        explicit_act_as: Option<&str>,
    ) -> Result<()> {
        self.ensure_local_write_allowed()?;
        draft
            .validate()
            .map_err(|e| TelegramError::Validation(format!("Invalid Bluesky draft: {e}")))?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let json = serde_json::to_string(draft)
            .map_err(|e| TelegramError::Serialization(e.to_string()))?;
        let now_ms = now_millis();
        let updated = self.store.with_conn(|conn| {
            conn.execute(
                "UPDATE bsky_drafts SET draft_json = ?1, updated_at_ms = ?2
                 WHERE draft_id = ?3 AND author_did = ?4",
                params![json, now_ms, draft_id, caller.did.as_str()],
            )
            .map_err(|e| TelegramError::Database(format!("update bsky_drafts: {e}")))
        })?;
        if updated == 0 {
            return Err(TelegramError::NotFound(format!(
                "Draft '{draft_id}' not found"
            )));
        }
        Ok(())
    }

    pub fn bsky_delete_draft_local(
        &self,
        draft_id: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<()> {
        self.ensure_local_write_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        self.store.with_conn(|conn| {
            conn.execute(
                "DELETE FROM bsky_drafts WHERE draft_id = ?1 AND author_did = ?2",
                params![draft_id, caller.did.as_str()],
            )
            .map_err(|e| TelegramError::Database(format!("delete bsky_drafts: {e}")))?;
            Ok(())
        })
    }

    pub fn bsky_get_drafts_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<GetDraftsOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let drafts = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT draft_id, draft_json FROM bsky_drafts
                     WHERE author_did = ?1 ORDER BY updated_at_ms DESC",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![caller.did.as_str()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut out = Vec::new();
            for row in rows.flatten() {
                if let Ok(draft) = serde_json::from_str::<Draft>(&row.1) {
                    let ts = now_datetime();
                    out.push(DraftView {
                        id: row.0,
                        draft,
                        created_at: ts.clone(),
                        updated_at: ts,
                    });
                }
            }
            Ok(out)
        })?;
        Ok(GetDraftsOutput {
            cursor: None,
            drafts,
        })
    }

    pub fn bsky_get_preferences_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<GetPreferencesOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let raw: Option<String> = self.store.with_conn(|conn| {
            conn.query_row(
                "SELECT prefs_json FROM bsky_preferences WHERE did = ?1",
                params![caller.did.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| TelegramError::Database(e.to_string()))
        })?;
        match raw {
            Some(json) => {
                let prefs: Vec<Preferences> = serde_json::from_str(&json)
                    .map_err(|e| TelegramError::Serialization(e.to_string()))?;
                Ok(GetPreferencesOutput { preferences: prefs })
            }
            None => Ok(GetPreferencesOutput {
                preferences: vec![Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
                    items: vec![SavedFeed {
                        id: "following".to_string(),
                        feed_type: "timeline".to_string(),
                        value: "following".to_string(),
                        pinned: true,
                    }],
                })],
            }),
        }
    }

    pub fn bsky_put_preferences_local(
        &self,
        preferences: &[Preferences],
        explicit_act_as: Option<&str>,
    ) -> Result<()> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        for pref in preferences {
            pref.validate()
                .map_err(|e| TelegramError::Validation(format!("Invalid preference: {e}")))?;
        }
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let json = serde_json::to_string(preferences)
            .map_err(|e| TelegramError::Serialization(e.to_string()))?;
        let now_ms = now_millis();
        self.store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bsky_preferences (did, prefs_json, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(did) DO UPDATE SET
                    prefs_json = excluded.prefs_json,
                    updated_at_ms = excluded.updated_at_ms",
                params![caller.did.as_str(), json, now_ms],
            )
            .map_err(|e| TelegramError::Database(format!("upsert bsky_preferences: {e}")))?;
            Ok(())
        })
    }
}

impl LocalCommunityRuntime {
    pub fn bsky_get_followers_local(
        &self,
        actor: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<GetFollowersOutput> {
        self.ensure_local_read_allowed()?;
        let subject_det = self.bsky_get_profile_local(actor, explicit_act_as)?;
        let followers = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT actor_did FROM bsky_interactions WHERE kind = 'follow' AND target_id = ?1")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![subject_det.did.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    out.push(detailed_to_profile_view(&p));
                }
            }
            Ok(out)
        })?;
        Ok(GetFollowersOutput {
            subject: detailed_to_profile_view(&subject_det),
            cursor: None,
            followers,
        })
    }

    pub fn bsky_get_follows_local(
        &self,
        actor: &str,
        explicit_act_as: Option<&str>,
    ) -> Result<GetFollowsOutput> {
        self.ensure_local_read_allowed()?;
        let subject_det = self.bsky_get_profile_local(actor, explicit_act_as)?;
        let follows = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT target_id FROM bsky_interactions WHERE kind = 'follow' AND actor_did = ?1")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![subject_det.did.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    out.push(detailed_to_profile_view(&p));
                }
            }
            Ok(out)
        })?;
        Ok(GetFollowsOutput {
            subject: detailed_to_profile_view(&subject_det),
            cursor: None,
            follows,
        })
    }

    pub fn bsky_get_blocks_local(&self, explicit_act_as: Option<&str>) -> Result<GetBlocksOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let blocks = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT target_id FROM bsky_interactions WHERE kind = 'block' AND actor_did = ?1")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![caller.did.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    out.push(detailed_to_profile_view(&p));
                }
            }
            Ok(out)
        })?;
        Ok(GetBlocksOutput {
            cursor: None,
            blocks,
        })
    }

    pub fn bsky_get_mutes_local(&self, explicit_act_as: Option<&str>) -> Result<GetMutesOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let mutes = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT target_id FROM bsky_interactions WHERE kind = 'mute' AND actor_did = ?1")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let dids: Vec<String> = stmt
                .query_map(params![caller.did.as_str()], |r| r.get(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for did in dids {
                if let Some(p) = read_profile_conn(conn, &did)? {
                    out.push(detailed_to_profile_view(&p));
                }
            }
            Ok(out)
        })?;
        Ok(GetMutesOutput {
            cursor: None,
            mutes,
        })
    }

    pub fn bsky_get_relationships_local(
        &self,
        actor: &str,
        others: &[String],
    ) -> Result<GetRelationshipsOutput> {
        self.ensure_local_read_allowed()?;
        let actor_did = self
            .store
            .with_conn(|conn| read_profile_conn(conn, actor))?
            .map(|p| p.did)
            .or_else(|| Did::parse(actor).ok());
        let relationships = self.store.with_conn(|conn| {
            let mut out = Vec::new();
            for other in others {
                let Some(other_did) = read_profile_conn(conn, other)?
                    .map(|p| p.did)
                    .or_else(|| Did::parse(other).ok())
                else {
                    continue;
                };
                let (following, followed_by) = if let Some(ref adid) = actor_did {
                    let fg: Option<String> = conn
                        .query_row(
                            "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'follow' AND target_id = ?2",
                            params![adid.as_str(), other_did.as_str()],
                            |r| r.get(0),
                        )
                        .optional()
                        .unwrap_or(None)
                        .flatten();
                    let fb: Option<String> = conn
                        .query_row(
                            "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'follow' AND target_id = ?2",
                            params![other_did.as_str(), adid.as_str()],
                            |r| r.get(0),
                        )
                        .optional()
                        .unwrap_or(None)
                        .flatten();
                    (
                        fg.and_then(|s| AtUri::parse(&s).ok()),
                        fb.and_then(|s| AtUri::parse(&s).ok()),
                    )
                } else {
                    (None, None)
                };
                let (blocking, blocked_by) = if let Some(ref adid) = actor_did {
                    let bg: Option<String> = conn
                        .query_row(
                            "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'block' AND target_id = ?2",
                            params![adid.as_str(), other_did.as_str()],
                            |r| r.get(0),
                        )
                        .optional()
                        .unwrap_or(None)
                        .flatten();
                    let bb: Option<String> = conn
                        .query_row(
                            "SELECT record_uri FROM bsky_interactions WHERE actor_did = ?1 AND kind = 'block' AND target_id = ?2",
                            params![other_did.as_str(), adid.as_str()],
                            |r| r.get(0),
                        )
                        .optional()
                        .unwrap_or(None)
                        .flatten();
                    (
                        bg.and_then(|s| AtUri::parse(&s).ok()),
                        bb.and_then(|s| AtUri::parse(&s).ok()),
                    )
                } else {
                    (None, None)
                };
                out.push(RelationshipResult::Relationship(Relationship {
                    did: other_did,
                    following,
                    followed_by,
                    blocking,
                    blocked_by,
                    blocking_by_list: None,
                    blocked_by_list: None,
                }));
            }
            Ok(out)
        })?;
        Ok(GetRelationshipsOutput {
            actor: actor_did,
            relationships,
        })
    }

    pub fn bsky_get_lists_local(&self, actor: &str) -> Result<GetListsOutput> {
        self.ensure_local_read_allowed()?;
        let target_did = self
            .store
            .with_conn(|conn| read_profile_conn(conn, actor))?
            .map(|p| p.did.as_str().to_string())
            .unwrap_or_else(|| actor.to_string());
        let lists = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT list_json FROM bsky_lists WHERE creator_did = ?1 ORDER BY updated_at_ms DESC")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let out: Vec<ListView> = stmt
                .query_map(params![target_did], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .filter_map(|s| serde_json::from_str::<ListView>(&s).ok())
                .collect();
            Ok(out)
        })?;
        Ok(GetListsOutput {
            cursor: None,
            lists,
        })
    }

    pub fn bsky_get_list_local(&self, list_uri: &AtUri) -> Result<GetListOutput> {
        self.ensure_local_read_allowed()?;
        self.store.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT list_json FROM bsky_lists WHERE uri = ?1",
                    params![list_uri.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let Some(json) = raw else {
                return Err(TelegramError::NotFound(format!(
                    "List '{}' not found locally",
                    list_uri.as_str()
                )));
            };
            let list: ListView = serde_json::from_str(&json)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let mut stmt = conn
                .prepare("SELECT subject_did, item_uri FROM bsky_list_items WHERE list_uri = ?1")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let pairs: Vec<(String, String)> = stmt
                .query_map(params![list_uri.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut items = Vec::new();
            for (sdid, item_uri_s) in pairs {
                if let (Ok(item_uri), Some(p)) =
                    (AtUri::parse(&item_uri_s), read_profile_conn(conn, &sdid)?)
                {
                    items.push(ListItemView {
                        uri: item_uri,
                        subject: detailed_to_profile_view(&p),
                    });
                }
            }
            Ok(GetListOutput {
                cursor: None,
                list,
                items,
            })
        })
    }

    pub fn bsky_search_posts_local(
        &self,
        q: &str,
        limit: Option<u32>,
        explicit_act_as: Option<&str>,
    ) -> Result<SearchPostsOutput> {
        self.ensure_local_read_allowed()?;
        let viewer_did = self
            .bsky_resolve_caller_profile(explicit_act_as)
            .ok()
            .map(|p| p.did);
        let lim = limit.unwrap_or(25).clamp(1, 100) as i64;
        let pattern = format!("%{}%", escape_sql_like(&q.trim().to_lowercase()));
        let posts = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT post_view_json FROM bsky_posts
                     WHERE lower(text) LIKE ?1 ESCAPE '\\'
                     ORDER BY indexed_at_ms DESC LIMIT ?2",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![pattern, lim], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut out = Vec::new();
            for raw in rows.flatten() {
                if let Ok(pv) = serde_json::from_str::<PostView>(&raw) {
                    out.push(hydrate_post_view_conn(conn, pv, viewer_did.as_ref()));
                }
            }
            Ok(out)
        })?;
        let hits = posts.len() as u64;
        Ok(SearchPostsOutput {
            cursor: None,
            hits_total: Some(hits),
            posts,
        })
    }

    pub fn bsky_search_actors_local(
        &self,
        q: &str,
        limit: Option<u32>,
    ) -> Result<SearchActorsOutput> {
        self.ensure_local_read_allowed()?;
        let lim = limit.unwrap_or(25).clamp(1, 100) as i64;
        let pattern = format!("%{}%", escape_sql_like(&q.trim().to_lowercase()));
        let actors = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT profile_json FROM bsky_profiles
                     WHERE lower(handle) LIKE ?1 ESCAPE '\\'
                        OR lower(COALESCE(display_name, '')) LIKE ?1 ESCAPE '\\'
                     ORDER BY updated_at_ms DESC LIMIT ?2",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let out: Vec<ProfileView> = stmt
                .query_map(params![pattern, lim], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .filter_map(|s| serde_json::from_str::<ProfileViewDetailed>(&s).ok())
                .map(|p| detailed_to_profile_view(&p))
                .collect();
            Ok(out)
        })?;
        Ok(SearchActorsOutput {
            cursor: None,
            actors,
        })
    }

    pub fn bsky_get_trends_local(&self, limit: Option<u32>) -> Result<GetTrendsOutput> {
        self.ensure_local_read_allowed()?;
        let lim = limit.unwrap_or(5).clamp(1, 20) as usize;
        let texts: Vec<String> = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT text FROM bsky_posts ORDER BY indexed_at_ms DESC LIMIT 200")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let out: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            Ok(out)
        })?;
        let mut counts: HashMap<String, u64> = HashMap::new();
        for text in &texts {
            for token in text.split_whitespace() {
                if let Some(tag) = token.strip_prefix('#') {
                    let clean: String = tag
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    if !clean.is_empty() {
                        *counts.entry(clean.to_lowercase()).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut sorted: Vec<(String, u64)> = counts.into_iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let ts = now_datetime();
        let trends = sorted
            .into_iter()
            .take(lim)
            .map(|(tag, post_count)| TrendView {
                topic: tag.clone(),
                display_name: format!("#{tag}"),
                link: format!("/search?q=%23{tag}"),
                started_at: ts.clone(),
                post_count,
                status: None,
                category: None,
                actors: Vec::new(),
            })
            .collect();
        Ok(GetTrendsOutput { trends })
    }

    pub fn bsky_list_notifications_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<ListNotificationsOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let notifications = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT notif_json, is_read FROM bsky_notifications
                     WHERE recipient_did = ?1 ORDER BY indexed_at_ms DESC LIMIT 50",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![caller.did.as_str()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut out = Vec::new();
            for row in rows.flatten() {
                if let Ok(mut n) = serde_json::from_str::<Notification>(&row.0) {
                    n.is_read = row.1 != 0;
                    out.push(n);
                }
            }
            Ok(out)
        })?;
        Ok(ListNotificationsOutput {
            cursor: None,
            notifications,
            priority: None,
            seen_at: None,
        })
    }

    pub fn bsky_get_grouped_notifications_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<GetGroupedNotificationsOutput> {
        self.ensure_local_read_allowed()?;
        let flat = self.bsky_list_notifications_local(explicit_act_as)?;
        let mut buckets: BTreeMap<String, Vec<Notification>> = BTreeMap::new();
        for n in flat.notifications {
            let subj = n
                .reason_subject
                .as_ref()
                .map(|u| u.as_str())
                .unwrap_or("none");
            let key = format!("{}:{subj}", n.reason.as_str());
            buckets.entry(key).or_default().push(n);
        }
        let notifications = buckets
            .into_iter()
            .filter_map(|(key, group)| {
                let first = group.first()?;
                let reason: NotificationReason = first.reason.clone();
                let reason_subject = first.reason_subject.clone();
                let is_read = group.iter().all(|n| n.is_read);
                let indexed_at = first.indexed_at.clone();
                Some(GroupedNotification {
                    key,
                    reason,
                    reason_subject,
                    notifications: group,
                    is_read,
                    indexed_at,
                })
            })
            .collect();
        Ok(GetGroupedNotificationsOutput {
            cursor: None,
            notifications,
            priority: None,
            seen_at: None,
        })
    }

    pub fn bsky_get_unread_count_local(
        &self,
        explicit_act_as: Option<&str>,
    ) -> Result<GetUnreadCountOutput> {
        self.ensure_local_read_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let count: i64 = self.store.with_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM bsky_notifications WHERE recipient_did = ?1 AND is_read = 0",
                params![caller.did.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| TelegramError::Database(e.to_string()))
        })?;
        Ok(GetUnreadCountOutput {
            count: count.max(0) as u64,
        })
    }

    pub fn bsky_update_seen_local(&self, explicit_act_as: Option<&str>) -> Result<()> {
        self.ensure_local_write_allowed()?;
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        self.store.with_conn(|conn| {
            conn.execute(
                "UPDATE bsky_notifications SET is_read = 1 WHERE recipient_did = ?1",
                params![caller.did.as_str()],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })
    }

    pub fn bsky_query_labels_local(&self, uri_patterns: &[String]) -> Result<QueryLabelsOutput> {
        self.ensure_local_read_allowed()?;
        let labels = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT uri, label_json FROM bsky_labels WHERE neg = 0 ORDER BY cts DESC")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .collect();
            let mut out = Vec::new();
            for (uri, raw) in rows {
                let matched = uri_patterns.is_empty()
                    || uri_patterns.iter().any(|p| {
                        if let Some(prefix) = p.strip_suffix('*') {
                            uri.starts_with(prefix)
                        } else {
                            uri == *p
                        }
                    });
                if matched {
                    if let Ok(lbl) = serde_json::from_str::<Label>(&raw) {
                        out.push(lbl);
                    }
                }
            }
            Ok(out)
        })?;
        Ok(QueryLabelsOutput {
            cursor: None,
            labels,
        })
    }

    pub fn bsky_create_report_local(
        &self,
        input: &CreateReportInput,
        explicit_act_as: Option<&str>,
    ) -> Result<CreateReportOutput> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let caller = self.bsky_resolve_caller_profile(explicit_act_as)?;
        let now_ms = now_millis();
        let created_at = now_datetime();
        let subject_key = match &input.subject {
            atproto_core::lexicon::com_atproto::moderation::ReportSubject::RepoRef { did } => {
                did.as_str().to_string()
            }
            atproto_core::lexicon::com_atproto::moderation::ReportSubject::StrongRef(sr) => {
                sr.uri.as_str().to_string()
            }
        };
        let event_id = self.store.with_conn(|conn| {
            let next_id: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(event_id), 0) + 1 FROM bsky_ozone_events",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(1);
            let event_json = serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string());
            conn.execute(
                "INSERT INTO bsky_ozone_events (event_id, subject_key, review_state, event_json, status_json, created_at_ms)
                 VALUES (?1, ?2, 'tools.ozone.moderation.defs#reviewOpen', ?3, NULL, ?4)",
                params![next_id, subject_key, event_json, now_ms],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(next_id)
        })?;
        Ok(CreateReportOutput {
            id: event_id,
            reason_type: input.reason_type.clone(),
            reason: input.reason.clone(),
            subject: input.subject.clone(),
            reported_by: caller.did,
            created_at,
        })
    }

    pub fn bsky_ozone_emit_event_local(&self, input: &EmitEventInput) -> Result<ModEventView> {
        self.ensure_local_write_allowed()?;
        self.mark_guest_dirty_if_unbound();
        let now_ms = now_millis();
        let ts = now_datetime();
        let subject_key = match &input.subject {
            OzoneSubject::RepoRef { did } => did.as_str().to_string(),
            OzoneSubject::StrongRef(sr) => sr.uri.as_str().to_string(),
        };
        let (review_state, review_state_str) = match &input.event {
            ModEvent::Escalate(_) => (
                SubjectReviewState::ReviewEscalated,
                "tools.ozone.moderation.defs#reviewEscalated",
            ),
            ModEvent::Acknowledge(_) | ModEvent::Takedown(_) => (
                SubjectReviewState::ReviewClosed,
                "tools.ozone.moderation.defs#reviewClosed",
            ),
            _ => (
                SubjectReviewState::ReviewOpen,
                "tools.ozone.moderation.defs#reviewOpen",
            ),
        };
        self.store.with_conn(|conn| {
            let next_id: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(event_id), 0) + 1 FROM bsky_ozone_events",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(1);
            let view = ModEventView {
                id: next_id,
                event: input.event.clone(),
                subject: input.subject.clone(),
                subject_blob_cids: input.subject_blob_cids.clone().unwrap_or_default(),
                created_by: input.created_by.clone(),
                created_at: ts.clone(),
                creator_handle: None,
                subject_handle: None,
                mod_tool: input.mod_tool.clone(),
            };
            let status = SubjectStatusView {
                id: next_id,
                subject: input.subject.clone(),
                hosting: None,
                subject_blob_cids: input.subject_blob_cids.clone(),
                subject_repo_handle: None,
                updated_at: ts.clone(),
                created_at: ts.clone(),
                review_state,
                comment: None,
                priority_score: None,
                mute_until: None,
                mute_reporting_until: None,
                last_reviewed_by: Some(input.created_by.clone()),
                last_reviewed_at: Some(ts),
                last_reported_at: None,
                last_appealed_at: None,
                takendown: matches!(input.event, ModEvent::Takedown(_)).then_some(true),
                appealed: None,
                suspend_until: None,
                tags: None,
                account_stats: None,
                records_stats: None,
            };
            let ev_json = serde_json::to_string(&view)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let st_json = serde_json::to_string(&status)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            conn.execute(
                "INSERT INTO bsky_ozone_events (event_id, subject_key, review_state, event_json, status_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![next_id, subject_key, review_state_str, ev_json, st_json, now_ms],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(view)
        })
    }

    pub fn bsky_ozone_query_events_local(&self) -> Result<QueryEventsOutput> {
        self.ensure_local_read_allowed()?;
        let events = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT event_json FROM bsky_ozone_events ORDER BY event_id DESC LIMIT 50")
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let out: Vec<ModEventView> = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .filter_map(|s| serde_json::from_str::<ModEventView>(&s).ok())
                .collect();
            Ok(out)
        })?;
        Ok(QueryEventsOutput {
            cursor: None,
            events,
        })
    }

    pub fn bsky_ozone_query_statuses_local(&self) -> Result<QueryStatusesOutput> {
        self.ensure_local_read_allowed()?;
        let subject_statuses = self.store.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT status_json FROM bsky_ozone_events WHERE status_json IS NOT NULL ORDER BY event_id DESC LIMIT 50",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let out: Vec<SubjectStatusView> = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .flatten()
                .filter_map(|s| serde_json::from_str::<SubjectStatusView>(&s).ok())
                .collect();
            Ok(out)
        })?;
        Ok(QueryStatusesOutput {
            cursor: None,
            subject_statuses,
        })
    }

    /// Returns total row count across all 12 additive `bsky_*` SQLite tables (for account-switch isolation verification).
    pub fn bsky_total_cached_rows(&self) -> Result<i64> {
        const TABLES: &[&str] = &[
            "bsky_sessions",
            "bsky_profiles",
            "bsky_posts",
            "bsky_interactions",
            "bsky_preferences",
            "bsky_drafts",
            "bsky_lists",
            "bsky_list_items",
            "bsky_notifications",
            "bsky_labels",
            "bsky_feed_generators",
            "bsky_ozone_events",
        ];
        self.store.with_conn(|conn| {
            let mut total = 0i64;
            for table in TABLES {
                let cnt: i64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .map_err(|e| TelegramError::Database(format!("count {table}: {e}")))?;
                total += cnt;
            }
            Ok(total)
        })
    }
}
