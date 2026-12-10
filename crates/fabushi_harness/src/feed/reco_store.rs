//! SQLite schema v10 migration and durable persistence for the Fabushi Recommendation Engine:
//! `user_interest_profile`, `user_interest_topics`, `user_interest_authors`,
//! `user_content_signals`, and `autonomous_publish_audit`.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::feed::reco_embed::{bytes_to_vec_128, vec_to_bytes_128};
use crate::feed::reco_engine::{AutonomousValueBreakdown, AutonomousValueDecision};
use crate::feed::reco_profile::{
    ArchetypeAffinity, AuthorAffinity, TopicAffinity, UserContentSignal, UserInterestProfile,
};
use crate::feed::store::{FeedStore, SINGLETON_ID};
use crate::feed::types::FeedError;
use crate::storage::StorageError;

const MAX_SIGNAL_HISTORY_ROWS: i64 = 1_000;
const MAX_AUDIT_HISTORY_ROWS: i64 = 300;

/// Idempotent SQLite v10 DDL adding persistent multi-horizon user profiling and audit tables.
pub const RECO_SCHEMA_V10_SQL: &str = "
CREATE TABLE IF NOT EXISTS user_interest_profile (
    id TEXT PRIMARY KEY,
    short_term_vec BLOB NOT NULL,
    long_term_vec BLOB NOT NULL,
    negative_vec BLOB NOT NULL,
    archetypes_json TEXT NOT NULL DEFAULT '{}',
    muted_topics_json TEXT NOT NULL DEFAULT '[]',
    muted_authors_json TEXT NOT NULL DEFAULT '[]',
    autonomous_dismiss_count_7d INTEGER NOT NULL DEFAULT 0,
    autonomous_positive_count_7d INTEGER NOT NULL DEFAULT 0,
    total_impressions INTEGER NOT NULL DEFAULT 0,
    total_engagements INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS user_interest_topics (
    profile_id TEXT NOT NULL,
    topic TEXT NOT NULL,
    short_pos REAL NOT NULL DEFAULT 0.0,
    long_pos REAL NOT NULL DEFAULT 0.0,
    neg_weight REAL NOT NULL DEFAULT 0.0,
    impressions INTEGER NOT NULL DEFAULT 0,
    pos_events INTEGER NOT NULL DEFAULT 0,
    neg_events INTEGER NOT NULL DEFAULT 0,
    last_event_ms INTEGER NOT NULL DEFAULT 0,
    source_mask INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (profile_id, topic)
);
CREATE INDEX IF NOT EXISTS idx_user_interest_topics_last
    ON user_interest_topics(profile_id, last_event_ms DESC);

CREATE TABLE IF NOT EXISTS user_interest_authors (
    profile_id TEXT NOT NULL,
    author_id TEXT NOT NULL,
    score REAL NOT NULL DEFAULT 0.0,
    impressions INTEGER NOT NULL DEFAULT 0,
    neg_events INTEGER NOT NULL DEFAULT 0,
    last_event_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (profile_id, author_id)
);

CREATE TABLE IF NOT EXISTS user_content_signals (
    signal_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    post_id TEXT,
    author_id TEXT,
    archetype TEXT,
    topics_json TEXT NOT NULL DEFAULT '[]',
    weight REAL NOT NULL DEFAULT 1.0,
    is_autonomous INTEGER NOT NULL DEFAULT 0,
    occurred_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_user_content_signals_time
    ON user_content_signals(occurred_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_user_content_signals_post_kind
    ON user_content_signals(post_id, kind)
    WHERE post_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS autonomous_publish_audit (
    audit_id TEXT PRIMARY KEY,
    author_id TEXT NOT NULL,
    bot_id INTEGER,
    title TEXT NOT NULL,
    archetype TEXT NOT NULL DEFAULT '',
    accepted INTEGER NOT NULL,
    expected_value REAL NOT NULL,
    threshold REAL NOT NULL,
    reject_reason TEXT,
    breakdown_json TEXT NOT NULL DEFAULT '{}',
    matched_interests_json TEXT NOT NULL DEFAULT '[]',
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_autonomous_publish_audit_time
    ON autonomous_publish_audit(created_at_ms DESC);
";

/// Idempotent v9 -> v10 schema migration creating recommendation profile and audit tables.
pub(crate) fn migrate_v10(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(RECO_SCHEMA_V10_SQL)?;
    Ok(())
}

/// Persisted audit record for every autonomous Moment publish accept/reject decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutonomousPublishAuditRow {
    pub audit_id: String,
    pub author_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    pub title: String,
    pub archetype: String,
    pub accepted: bool,
    pub expected_value: f32,
    pub threshold: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_reason: Option<String>,
    pub breakdown: AutonomousValueBreakdown,
    pub matched_interests: Vec<String>,
    pub created_at_ms: i64,
}

impl AutonomousPublishAuditRow {
    pub fn from_decision(
        author_id: &str,
        bot_id: Option<i64>,
        title: &str,
        decision: &AutonomousValueDecision,
        now_ms: i64,
    ) -> Self {
        Self {
            audit_id: format!("aud_{}", Uuid::new_v4().simple()),
            author_id: author_id.trim().to_string(),
            bot_id,
            title: title.trim().chars().take(140).collect(),
            archetype: decision.breakdown.inferred_archetype.clone(),
            accepted: decision.accepted,
            expected_value: decision.expected_value,
            threshold: decision.threshold,
            reject_reason: decision.reject_reason.clone(),
            breakdown: decision.breakdown.clone(),
            matched_interests: decision.matched_interests.clone(),
            created_at_ms: now_ms,
        }
    }
}

impl FeedStore {
    /// Loads the persisted singleton [`UserInterestProfile`] (or initializes defaults if empty).
    pub fn get_user_interest_profile(&self) -> Result<UserInterestProfile, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.db
            .with_reader(|conn| load_profile_on_conn(conn, now_ms))
            .map_err(FeedError::from)
    }

    /// Atomically saves the full [`UserInterestProfile`] across profile, topics, and authors tables.
    pub fn save_user_interest_profile(
        &self,
        profile: &UserInterestProfile,
    ) -> Result<(), FeedError> {
        self.db
            .with_conn_mut(|conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                save_profile_on_tx(&tx, profile)?;
                tx.commit()?;
                Ok(())
            })
            .map_err(FeedError::from)
    }

    /// Transactionally ingests a single [`UserContentSignal`], updates [`UserInterestProfile`],
    /// and logs the bounded signal event.
    pub fn record_user_content_signal(
        &self,
        sig: &UserContentSignal,
    ) -> Result<UserInterestProfile, FeedError> {
        let now_ms = if sig.occurred_at_ms > 0 {
            sig.occurred_at_ms
        } else {
            Utc::now().timestamp_millis()
        };
        self.record_user_content_signals_batch(std::slice::from_ref(sig), now_ms)
    }

    /// Transactionally ingests a batch of [`UserContentSignal`]s in a single `IMMEDIATE` transaction.
    pub fn record_user_content_signals_batch(
        &self,
        signals: &[UserContentSignal],
        now_ms: i64,
    ) -> Result<UserInterestProfile, FeedError> {
        self.db
            .with_conn_mut(|conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut profile = load_profile_on_conn(&tx, now_ms)?;
                for sig in signals {
                    profile.apply_content_signal(sig, now_ms);
                    insert_signal_row_on_tx(&tx, sig, now_ms)?;
                }
                if !signals.is_empty() {
                    save_profile_on_tx(&tx, &profile)?;
                    prune_table_latest(
                        &tx,
                        "user_content_signals",
                        "occurred_at_ms",
                        MAX_SIGNAL_HISTORY_ROWS,
                    )?;
                }
                tx.commit()?;
                Ok(profile)
            })
            .map_err(FeedError::from)
    }

    /// Persists an [`AutonomousPublishAuditRow`] and bounds history to the latest 300 rows.
    pub fn record_autonomous_publish_audit(
        &self,
        row: &AutonomousPublishAuditRow,
    ) -> Result<(), FeedError> {
        let breakdown_json = serde_json::to_string(&row.breakdown)?;
        let interests_json = serde_json::to_string(&row.matched_interests)?;
        self.db
            .with_conn_mut(|conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                {
                    let mut stmt = tx.prepare_cached(
                        "INSERT INTO autonomous_publish_audit (
                            audit_id, author_id, bot_id, title, archetype, accepted,
                            expected_value, threshold, reject_reason, breakdown_json,
                            matched_interests_json, created_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    )?;
                    stmt.execute(params![
                        row.audit_id,
                        row.author_id,
                        row.bot_id,
                        row.title,
                        row.archetype,
                        if row.accepted { 1i64 } else { 0i64 },
                        row.expected_value as f64,
                        row.threshold as f64,
                        row.reject_reason,
                        breakdown_json,
                        interests_json,
                        row.created_at_ms,
                    ])?;
                }
                prune_table_latest(
                    &tx,
                    "autonomous_publish_audit",
                    "created_at_ms",
                    MAX_AUDIT_HISTORY_ROWS,
                )?;
                tx.commit()?;
                Ok(())
            })
            .map_err(FeedError::from)
    }

    /// Lists newest autonomous publish accept/reject audit records.
    pub fn list_autonomous_publish_audit(
        &self,
        limit: usize,
    ) -> Result<Vec<AutonomousPublishAuditRow>, FeedError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit.min(300)).unwrap_or(300);
        self.db
            .with_reader(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT audit_id, author_id, bot_id, title, archetype, accepted,
                            expected_value, threshold, reject_reason, breakdown_json,
                            matched_interests_json, created_at_ms
                     FROM autonomous_publish_audit
                     ORDER BY created_at_ms DESC, rowid DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![lim], |r| {
                    let accepted_int: i64 = r.get(5)?;
                    let breakdown_raw: String = r.get(9)?;
                    let interests_raw: String = r.get(10)?;
                    Ok(AutonomousPublishAuditRow {
                        audit_id: r.get(0)?,
                        author_id: r.get(1)?,
                        bot_id: r.get(2)?,
                        title: r.get(3)?,
                        archetype: r.get(4)?,
                        accepted: accepted_int != 0,
                        expected_value: r.get::<_, f64>(6)? as f32,
                        threshold: r.get::<_, f64>(7)? as f32,
                        reject_reason: r.get(8)?,
                        breakdown: serde_json::from_str(&breakdown_raw).unwrap_or_default(),
                        matched_interests: serde_json::from_str(&interests_raw).unwrap_or_default(),
                        created_at_ms: r.get(11)?,
                    })
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .map_err(FeedError::from)
    }

    /// Returns recorded `impression` counts per `post_id` for fatigue damping in feed ranking.
    pub fn post_impression_counts(
        &self,
        post_ids: &[String],
    ) -> Result<HashMap<String, u32>, FeedError> {
        if post_ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.db
            .with_reader(|conn| {
                let mut out = HashMap::new();
                let mut stmt = conn.prepare_cached(
                    "SELECT COUNT(*) FROM user_content_signals
                     WHERE post_id = ?1 AND kind = 'impression'",
                )?;
                for pid in post_ids {
                    let count: i64 = stmt.query_row(params![pid], |r| r.get(0))?;
                    if count > 0 {
                        out.insert(pid.clone(), count.min(u32::MAX as i64) as u32);
                    }
                }
                Ok(out)
            })
            .map_err(FeedError::from)
    }
}

fn load_profile_on_conn(
    conn: &Connection,
    now_ms: i64,
) -> Result<UserInterestProfile, StorageError> {
    let base_opt = {
        let mut stmt = conn.prepare_cached(
            "SELECT short_term_vec, long_term_vec, negative_vec, archetypes_json,
                    muted_topics_json, muted_authors_json, autonomous_dismiss_count_7d,
                    autonomous_positive_count_7d, total_impressions, total_engagements,
                    updated_at_ms
             FROM user_interest_profile WHERE id = ?1",
        )?;
        stmt.query_row(params![SINGLETON_ID], |r| {
            let short_blob: Vec<u8> = r.get(0)?;
            let long_blob: Vec<u8> = r.get(1)?;
            let neg_blob: Vec<u8> = r.get(2)?;
            let arch_raw: String = r.get(3)?;
            let muted_topics_raw: String = r.get(4)?;
            let muted_authors_raw: String = r.get(5)?;
            Ok(UserInterestProfile {
                short_term_vec: bytes_to_vec_128(&short_blob).to_vec(),
                long_term_vec: bytes_to_vec_128(&long_blob).to_vec(),
                negative_vec: bytes_to_vec_128(&neg_blob).to_vec(),
                topics: BTreeMap::new(),
                authors: BTreeMap::new(),
                archetypes: serde_json::from_str::<BTreeMap<String, ArchetypeAffinity>>(&arch_raw)
                    .unwrap_or_default(),
                muted_topics: serde_json::from_str(&muted_topics_raw).unwrap_or_default(),
                muted_authors: serde_json::from_str(&muted_authors_raw).unwrap_or_default(),
                autonomous_dismiss_count_7d: r.get::<_, i64>(6)?.max(0) as u32,
                autonomous_positive_count_7d: r.get::<_, i64>(7)?.max(0) as u32,
                total_impressions: r.get::<_, i64>(8)?.max(0) as u64,
                total_engagements: r.get::<_, i64>(9)?.max(0) as u64,
                updated_at_ms: r.get(10)?,
            })
        })
        .optional()?
    };

    let Some(mut profile) = base_opt else {
        return Ok(UserInterestProfile::new(now_ms));
    };

    if profile.archetypes.is_empty() {
        profile.archetypes = UserInterestProfile::new(now_ms).archetypes;
    }

    {
        let mut stmt = conn.prepare_cached(
            "SELECT topic, short_pos, long_pos, neg_weight, impressions,
                    pos_events, neg_events, last_event_ms, source_mask
             FROM user_interest_topics WHERE profile_id = ?1",
        )?;
        let rows = stmt.query_map(params![SINGLETON_ID], |r| {
            Ok((
                r.get::<_, String>(0)?,
                TopicAffinity {
                    short_pos: r.get::<_, f64>(1)? as f32,
                    long_pos: r.get::<_, f64>(2)? as f32,
                    neg_weight: r.get::<_, f64>(3)? as f32,
                    impressions: r.get::<_, i64>(4)?.max(0) as u32,
                    pos_events: r.get::<_, i64>(5)?.max(0) as u32,
                    neg_events: r.get::<_, i64>(6)?.max(0) as u32,
                    last_event_ms: r.get(7)?,
                    source_mask: r.get::<_, i64>(8)?.max(0) as u32,
                },
            ))
        })?;
        for row in rows {
            let (topic, aff) = row?;
            profile.topics.insert(topic, aff);
        }
    }

    {
        let mut stmt = conn.prepare_cached(
            "SELECT author_id, score, impressions, neg_events, last_event_ms
             FROM user_interest_authors WHERE profile_id = ?1",
        )?;
        let rows = stmt.query_map(params![SINGLETON_ID], |r| {
            Ok((
                r.get::<_, String>(0)?,
                AuthorAffinity {
                    score: r.get::<_, f64>(1)? as f32,
                    impressions: r.get::<_, i64>(2)?.max(0) as u32,
                    neg_events: r.get::<_, i64>(3)?.max(0) as u32,
                    last_event_ms: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (author_id, aff) = row?;
            profile.authors.insert(author_id, aff);
        }
    }

    Ok(profile)
}

fn save_profile_on_tx(
    tx: &Transaction<'_>,
    profile: &UserInterestProfile,
) -> Result<(), StorageError> {
    let short_blob = vec_to_bytes_128(&profile.short_term_array());
    let long_blob = vec_to_bytes_128(&profile.long_term_array());
    let neg_blob = vec_to_bytes_128(&profile.negative_array());
    let arch_json = serde_json::to_string(&profile.archetypes)?;
    let muted_topics_json = serde_json::to_string(&profile.muted_topics)?;
    let muted_authors_json = serde_json::to_string(&profile.muted_authors)?;

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO user_interest_profile (
                id, short_term_vec, long_term_vec, negative_vec, archetypes_json,
                muted_topics_json, muted_authors_json, autonomous_dismiss_count_7d,
                autonomous_positive_count_7d, total_impressions, total_engagements, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET
                short_term_vec = excluded.short_term_vec,
                long_term_vec = excluded.long_term_vec,
                negative_vec = excluded.negative_vec,
                archetypes_json = excluded.archetypes_json,
                muted_topics_json = excluded.muted_topics_json,
                muted_authors_json = excluded.muted_authors_json,
                autonomous_dismiss_count_7d = excluded.autonomous_dismiss_count_7d,
                autonomous_positive_count_7d = excluded.autonomous_positive_count_7d,
                total_impressions = excluded.total_impressions,
                total_engagements = excluded.total_engagements,
                updated_at_ms = excluded.updated_at_ms",
        )?;
        stmt.execute(params![
            SINGLETON_ID,
            short_blob,
            long_blob,
            neg_blob,
            arch_json,
            muted_topics_json,
            muted_authors_json,
            profile.autonomous_dismiss_count_7d as i64,
            profile.autonomous_positive_count_7d as i64,
            profile.total_impressions as i64,
            profile.total_engagements as i64,
            profile.updated_at_ms,
        ])?;
    }

    tx.execute(
        "DELETE FROM user_interest_topics WHERE profile_id = ?1",
        params![SINGLETON_ID],
    )?;
    if !profile.topics.is_empty() {
        let mut ins = tx.prepare_cached(
            "INSERT INTO user_interest_topics (
                profile_id, topic, short_pos, long_pos, neg_weight,
                impressions, pos_events, neg_events, last_event_ms, source_mask
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for (topic, aff) in &profile.topics {
            ins.execute(params![
                SINGLETON_ID,
                topic,
                aff.short_pos as f64,
                aff.long_pos as f64,
                aff.neg_weight as f64,
                aff.impressions as i64,
                aff.pos_events as i64,
                aff.neg_events as i64,
                aff.last_event_ms,
                aff.source_mask as i64,
            ])?;
        }
    }

    tx.execute(
        "DELETE FROM user_interest_authors WHERE profile_id = ?1",
        params![SINGLETON_ID],
    )?;
    if !profile.authors.is_empty() {
        let mut ins = tx.prepare_cached(
            "INSERT INTO user_interest_authors (
                profile_id, author_id, score, impressions, neg_events, last_event_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (author_id, aff) in &profile.authors {
            ins.execute(params![
                SINGLETON_ID,
                author_id,
                aff.score as f64,
                aff.impressions as i64,
                aff.neg_events as i64,
                aff.last_event_ms,
            ])?;
        }
    }

    Ok(())
}

fn insert_signal_row_on_tx(
    tx: &Transaction<'_>,
    sig: &UserContentSignal,
    now_ms: i64,
) -> Result<(), StorageError> {
    let signal_id = format!("sig_{}", Uuid::new_v4().simple());
    let topics_json = serde_json::to_string(&sig.topics)?;
    let ts = if sig.occurred_at_ms > 0 {
        sig.occurred_at_ms
    } else {
        now_ms
    };
    let mut stmt = tx.prepare_cached(
        "INSERT INTO user_content_signals (
            signal_id, kind, post_id, author_id, archetype, topics_json,
            weight, is_autonomous, occurred_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    stmt.execute(params![
        signal_id,
        sig.kind.as_str(),
        sig.post_id,
        sig.author_id,
        sig.archetype,
        topics_json,
        sig.weight_override.unwrap_or(1.0) as f64,
        if sig.is_autonomous_post { 1i64 } else { 0i64 },
        ts,
    ])?;
    Ok(())
}

fn prune_table_latest(
    tx: &Transaction<'_>,
    table: &str,
    ts_col: &str,
    keep_limit: i64,
) -> Result<(), StorageError> {
    let sql = format!(
        "DELETE FROM {table}
         WHERE rowid NOT IN (
             SELECT rowid FROM {table}
             ORDER BY {ts_col} DESC, rowid DESC
             LIMIT ?1
         )"
    );
    tx.execute(&sql, params![keep_limit])?;
    Ok(())
}
