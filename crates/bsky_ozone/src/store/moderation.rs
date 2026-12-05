//! Moderation event ledger, subject review status state machine, and report storage.

use chrono::{Duration, Utc};
use rusqlite::{OptionalExtension, params};

use atproto_core::lexicon::com_atproto::moderation::{ModerationReasonType, ReportSubject};
use atproto_core::lexicon::tools_ozone::moderation::{
    ModEvent, ModEventView, ModEventViewDetail, ModTool, OzoneSubject, SubjectReviewState,
    SubjectStatusView,
};
use atproto_core::syntax::{Datetime, Did, Handle};

use crate::error::{OzoneError, OzoneResult};
use crate::store::OzoneStore;
use crate::types::{
    QueryEventsFilter, QueryStatusesFilter, mod_event_type_str, parse_review_state,
    review_state_to_str, subject_key,
};

impl OzoneStore {
    /// Atomically appends a moderation event to `mod_events` and transitions `subject_statuses`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_mod_event(
        &self,
        event: &ModEvent,
        subject: &OzoneSubject,
        subject_blob_cids: &[String],
        created_by: &Did,
        creator_handle: Option<Handle>,
        subject_handle: Option<Handle>,
        mod_tool: Option<&ModTool>,
        external_id: Option<&str>,
    ) -> OzoneResult<ModEventView> {
        let now = Datetime::now();
        let now_utc = now.to_utc_chrono();
        let event_type = mod_event_type_str(event);
        let event_json = serde_json::to_string(event)?;
        let subj_key = subject_key(subject);
        let subject_json = serde_json::to_string(subject)?;
        let blob_cids_json = serde_json::to_string(subject_blob_cids)?;
        let mod_tool_json = mod_tool.map(serde_json::to_string).transpose()?;

        let mut conn = self.conn();
        let tx = conn.transaction()?;

        if let Some(ext_id) = external_id {
            let dup: Option<i64> = tx
                .query_row(
                    "SELECT id FROM mod_events WHERE external_id = ?1",
                    params![ext_id],
                    |r| r.get(0),
                )
                .optional()?;
            if dup.is_some() {
                return Err(OzoneError::DuplicateExternalId(format!(
                    "moderation event with externalId '{ext_id}' already exists"
                )));
            }
        }

        tx.execute(
            "INSERT INTO mod_events (
                event_type, event_json, subject_key, subject_json, subject_blob_cids_json,
                created_by, created_at, creator_handle, subject_handle, mod_tool_json, external_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                event_type,
                event_json,
                subj_key,
                subject_json,
                blob_cids_json,
                created_by.as_str(),
                now.as_str(),
                creator_handle.as_ref().map(|h| h.as_str()),
                subject_handle.as_ref().map(|h| h.as_str()),
                mod_tool_json.as_deref(),
                external_id,
            ],
        )?;
        let event_id = tx.last_insert_rowid();

        let existing = load_status_tx(&tx, &subj_key)?;
        let mut status = match existing {
            Some(st) => st,
            None => SubjectStatusView {
                id: 0,
                subject: subject.clone(),
                hosting: None,
                subject_blob_cids: if subject_blob_cids.is_empty() {
                    None
                } else {
                    Some(subject_blob_cids.to_vec())
                },
                subject_repo_handle: subject_handle.clone(),
                updated_at: now.clone(),
                created_at: now.clone(),
                review_state: SubjectReviewState::ReviewNone,
                comment: None,
                priority_score: None,
                mute_until: None,
                mute_reporting_until: None,
                last_reviewed_by: None,
                last_reviewed_at: None,
                last_reported_at: None,
                last_appealed_at: None,
                takendown: Some(false),
                appealed: Some(false),
                suspend_until: None,
                tags: Some(Vec::new()),
                account_stats: None,
                records_stats: None,
            },
        };

        if status.subject_repo_handle.is_none() && subject_handle.is_some() {
            status.subject_repo_handle = subject_handle.clone();
        }
        status.updated_at = now.clone();
        apply_event_to_status(&mut status, event, created_by, &now, now_utc);
        upsert_status_tx(&tx, &subj_key, &status)?;

        tx.commit()?;

        Ok(ModEventView {
            id: event_id,
            event: event.clone(),
            subject: subject.clone(),
            subject_blob_cids: subject_blob_cids.to_vec(),
            created_by: created_by.clone(),
            created_at: now,
            creator_handle,
            subject_handle,
            mod_tool: mod_tool.cloned(),
        })
    }

    /// Inserts a row into `reports` referencing the created `#modEventReport` ID.
    pub fn insert_report_row(
        &self,
        reason_type: &ModerationReasonType,
        reason: Option<&str>,
        subject: &ReportSubject,
        reported_by: &Did,
        created_at: &Datetime,
        mod_event_id: i64,
    ) -> OzoneResult<i64> {
        let subject_json = serde_json::to_string(subject)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO reports (reason_type, reason, subject_json, reported_by, created_at, mod_event_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                reason_type.as_str(),
                reason,
                subject_json,
                reported_by.as_str(),
                created_at.as_str(),
                mod_event_id,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Retrieves a single moderation event detail by ID.
    pub fn get_event(&self, id: i64) -> OzoneResult<Option<ModEventViewDetail>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, event_json, subject_json, subject_blob_cids_json, created_by, created_at, mod_tool_json
                     FROM mod_events WHERE id = ?1",
                    params![id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, Option<String>>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((id, event_json, subject_json, _blobs_json, created_by_s, created_at_s, mod_tool_s)) =
                row
            else {
                return Ok(None);
            };
            let event: ModEvent = serde_json::from_str(&event_json)?;
            let subject: serde_json::Value = serde_json::from_str(&subject_json)?;
            let mod_tool: Option<ModTool> = mod_tool_s.as_deref().map(serde_json::from_str).transpose()?;
            Ok(Some(ModEventViewDetail {
                id,
                event,
                subject,
                subject_blobs: Vec::new(),
                created_by: Did::parse(&created_by_s)?,
                created_at: Datetime::parse(&created_at_s)?,
                mod_tool,
            }))
        })
    }

    /// Queries moderation events with filtering and deterministic ID cursor pagination.
    pub fn query_events(
        &self,
        filter: &QueryEventsFilter,
    ) -> OzoneResult<(Vec<ModEventView>, Option<String>)> {
        let limit = filter.limit.clamp(1, 100);
        self.with_reader(|conn| {
            let sql = if filter.sort_asc {
                "SELECT id, event_type, event_json, subject_key, subject_json, subject_blob_cids_json,
                        created_by, created_at, creator_handle, subject_handle, mod_tool_json
                 FROM mod_events ORDER BY id ASC"
            } else {
                "SELECT id, event_type, event_json, subject_key, subject_json, subject_blob_cids_json,
                        created_by, created_at, creator_handle, subject_handle, mod_tool_json
                 FROM mod_events ORDER BY id DESC"
            };
            let mut stmt = conn.prepare_cached(sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })?;

            let mut matched = Vec::new();
            let mut has_more = false;
            for row in rows {
                let (
                    id,
                    event_type,
                    event_json,
                    subj_key,
                    subject_json,
                    blob_cids_json,
                    created_by_s,
                    created_at_s,
                    creator_h,
                    subject_h,
                    mod_tool_s,
                ) = row?;

                if let Some(cur) = filter.cursor {
                    if filter.sort_asc && id <= cur {
                        continue;
                    }
                    if !filter.sort_asc && id >= cur {
                        continue;
                    }
                }
                if let Some(subj) = &filter.subject
                    && subj_key != *subj
                {
                    continue;
                }
                if !filter.types.is_empty()
                    && !filter
                        .types
                        .iter()
                        .any(|t| t == &event_type || event_type.ends_with(&format!("#{t}")))
                {
                    continue;
                }
                if let Some(cb) = &filter.created_by
                    && created_by_s != cb.as_str()
                {
                    continue;
                }

                let event: ModEvent = serde_json::from_str(&event_json)?;
                if filter.has_comment == Some(true) && !event_has_comment(&event) {
                    continue;
                }
                if matched.len() == limit {
                    has_more = true;
                    break;
                }

                let subject: OzoneSubject = serde_json::from_str(&subject_json)?;
                let subject_blob_cids: Vec<String> = serde_json::from_str(&blob_cids_json)?;
                let mod_tool: Option<ModTool> =
                    mod_tool_s.as_deref().map(serde_json::from_str).transpose()?;
                matched.push(ModEventView {
                    id,
                    event,
                    subject,
                    subject_blob_cids,
                    created_by: Did::parse(&created_by_s)?,
                    created_at: Datetime::parse(&created_at_s)?,
                    creator_handle: creator_h.as_deref().and_then(|h| Handle::parse(h).ok()),
                    subject_handle: subject_h.as_deref().and_then(|h| Handle::parse(h).ok()),
                    mod_tool,
                });
            }

            let next_cursor = if has_more {
                matched.last().map(|e| e.id.to_string())
            } else {
                None
            };
            Ok((matched, next_cursor))
        })
    }

    /// Queries subject moderation queue statuses with filtering and ID cursor pagination.
    pub fn query_statuses(
        &self,
        filter: &QueryStatusesFilter,
    ) -> OzoneResult<(Vec<SubjectStatusView>, Option<String>)> {
        let limit = filter.limit.clamp(1, 100);
        let now_utc = Utc::now();
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, subject_key, subject_json, subject_repo_handle, review_state, comment,
                        priority_score, mute_until, mute_reporting_until, last_reviewed_by,
                        last_reviewed_at, last_reported_at, last_appealed_at, takendown, appealed,
                        suspend_until, tags_json, created_at, updated_at
                 FROM subject_statuses ORDER BY id DESC",
            )?;
            let rows = stmt.query_map([], decode_status_row)?;

            let mut matched = Vec::new();
            let mut has_more = false;
            for row in rows {
                let (subj_key, status) = row??;
                if let Some(cur) = filter.cursor
                    && status.id >= cur
                {
                    continue;
                }
                if let Some(subj) = &filter.subject
                    && subj_key != *subj
                {
                    continue;
                }
                if let Some(rs) = filter.review_state
                    && status.review_state != rs
                {
                    continue;
                }
                if let Some(td) = filter.takendown
                    && status.takendown.unwrap_or(false) != td
                {
                    continue;
                }
                if let Some(ap) = filter.appealed
                    && status.appealed.unwrap_or(false) != ap
                {
                    continue;
                }
                if let Some(min_prio) = filter.min_priority_score
                    && status.priority_score.unwrap_or(0) < min_prio
                {
                    continue;
                }
                if filter.only_muted == Some(true) {
                    let is_muted = status
                        .mute_until
                        .as_ref()
                        .is_some_and(|m| m.to_utc_chrono() > now_utc);
                    if !is_muted {
                        continue;
                    }
                }
                let tags = status.tags.as_deref().unwrap_or(&[]);
                if !filter.tags.is_empty() && !filter.tags.iter().all(|t| tags.iter().any(|x| x == t)) {
                    continue;
                }
                if !filter.exclude_tags.is_empty()
                    && filter
                        .exclude_tags
                        .iter()
                        .any(|t| tags.iter().any(|x| x == t))
                {
                    continue;
                }
                if matched.len() == limit {
                    has_more = true;
                    break;
                }
                matched.push(status);
            }

            let next_cursor = if has_more {
                matched.last().map(|s| s.id.to_string())
            } else {
                None
            };
            Ok((matched, next_cursor))
        })
    }

    /// Fetches the current [`SubjectStatusView`] for `subj_key` if one exists.
    pub fn get_subject_status(&self, subj_key: &str) -> OzoneResult<Option<SubjectStatusView>> {
        self.with_reader(|conn| load_status_conn(conn, subj_key))
    }
}

fn apply_event_to_status(
    status: &mut SubjectStatusView,
    event: &ModEvent,
    actor: &Did,
    now: &Datetime,
    now_utc: chrono::DateTime<Utc>,
) {
    match event {
        ModEvent::Takedown(td) => {
            status.takendown = Some(true);
            status.review_state = SubjectReviewState::ReviewClosed;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if let Some(hours) = td.duration_in_hours {
                status.suspend_until = Some(Datetime::from_utc(now_utc + Duration::hours(hours as i64)));
            } else {
                status.suspend_until = None;
            }
            if td.comment.is_some() {
                status.comment = td.comment.clone();
            }
        }
        ModEvent::ReverseTakedown(rt) => {
            status.takendown = Some(false);
            status.suspend_until = None;
            status.review_state = SubjectReviewState::ReviewClosed;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if rt.comment.is_some() {
                status.comment = rt.comment.clone();
            }
        }
        ModEvent::Label(lbl) => {
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if status.review_state == SubjectReviewState::ReviewNone {
                status.review_state = SubjectReviewState::ReviewOpen;
            }
            if lbl.comment.is_some() {
                status.comment = lbl.comment.clone();
            }
        }
        ModEvent::Acknowledge(ack) => {
            status.review_state = SubjectReviewState::ReviewClosed;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if ack.comment.is_some() {
                status.comment = ack.comment.clone();
            }
        }
        ModEvent::Escalate(esc) => {
            status.review_state = SubjectReviewState::ReviewEscalated;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if esc.comment.is_some() {
                status.comment = esc.comment.clone();
            }
        }
        ModEvent::Report(rep) => {
            if rep.report_type == ModerationReasonType::ReasonAppeal {
                status.appealed = Some(true);
                status.last_appealed_at = Some(now.clone());
                if status.review_state != SubjectReviewState::ReviewEscalated {
                    status.review_state = SubjectReviewState::ReviewOpen;
                }
            } else {
                status.last_reported_at = Some(now.clone());
                if matches!(
                    status.review_state,
                    SubjectReviewState::ReviewClosed | SubjectReviewState::ReviewNone
                ) {
                    status.review_state = SubjectReviewState::ReviewOpen;
                }
            }
        }
        ModEvent::ResolveAppeal(ra) => {
            status.appealed = Some(false);
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if ra.comment.is_some() {
                status.comment = ra.comment.clone();
            }
        }
        ModEvent::Comment(c) => {
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
            if c.sticky == Some(true) && c.comment.is_some() {
                status.comment = c.comment.clone();
            }
        }
        ModEvent::Mute(m) => {
            status.mute_until =
                Some(Datetime::from_utc(now_utc + Duration::hours(m.duration_in_hours as i64)));
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::Unmute(_) => {
            status.mute_until = None;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::MuteReporter(mr) => {
            let hrs = mr.duration_in_hours.unwrap_or(24) as i64;
            status.mute_reporting_until = Some(Datetime::from_utc(now_utc + Duration::hours(hrs)));
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::UnmuteReporter(_) => {
            status.mute_reporting_until = None;
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::Tag(tag_evt) => {
            let mut tags = status.tags.clone().unwrap_or_default();
            for t in &tag_evt.add {
                if !t.is_empty() && !tags.iter().any(|x| x == t) {
                    tags.push(t.clone());
                }
            }
            tags.retain(|t| !tag_evt.remove.iter().any(|r| r == t));
            status.tags = Some(tags);
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::PriorityScore(ps) => {
            status.priority_score = Some(ps.score);
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
        ModEvent::Email(_) | ModEvent::Divert(_) => {
            status.last_reviewed_by = Some(actor.clone());
            status.last_reviewed_at = Some(now.clone());
        }
    }
}

fn event_has_comment(event: &ModEvent) -> bool {
    let comment = match event {
        ModEvent::Takedown(e) => e.comment.as_deref(),
        ModEvent::ReverseTakedown(e) => e.comment.as_deref(),
        ModEvent::Comment(e) => e.comment.as_deref(),
        ModEvent::Report(e) => e.comment.as_deref(),
        ModEvent::Label(e) => e.comment.as_deref(),
        ModEvent::Acknowledge(e) => e.comment.as_deref(),
        ModEvent::Escalate(e) => e.comment.as_deref(),
        ModEvent::Mute(e) => e.comment.as_deref(),
        ModEvent::Unmute(e) => e.comment.as_deref(),
        ModEvent::MuteReporter(e) => e.comment.as_deref(),
        ModEvent::UnmuteReporter(e) => e.comment.as_deref(),
        ModEvent::Email(e) => e.comment.as_deref(),
        ModEvent::ResolveAppeal(e) => e.comment.as_deref(),
        ModEvent::Divert(e) => e.comment.as_deref(),
        ModEvent::Tag(e) => e.comment.as_deref(),
        ModEvent::PriorityScore(e) => e.comment.as_deref(),
    };
    comment.is_some_and(|c| !c.trim().is_empty())
}

fn load_status_tx(
    tx: &rusqlite::Transaction<'_>,
    subj_key: &str,
) -> OzoneResult<Option<SubjectStatusView>> {
    load_status_conn(tx, subj_key)
}

fn load_status_conn(
    conn: &rusqlite::Connection,
    subj_key: &str,
) -> OzoneResult<Option<SubjectStatusView>> {
    let row = conn
        .query_row(
            "SELECT id, subject_key, subject_json, subject_repo_handle, review_state, comment,
                    priority_score, mute_until, mute_reporting_until, last_reviewed_by,
                    last_reviewed_at, last_reported_at, last_appealed_at, takendown, appealed,
                    suspend_until, tags_json, created_at, updated_at
             FROM subject_statuses WHERE subject_key = ?1",
            params![subj_key],
            decode_status_row,
        )
        .optional()?;
    match row {
        Some(res) => Ok(Some(res?.1)),
        None => Ok(None),
    }
}

fn upsert_status_tx(
    tx: &rusqlite::Transaction<'_>,
    subj_key: &str,
    st: &SubjectStatusView,
) -> OzoneResult<()> {
    let subject_json = serde_json::to_string(&st.subject)?;
    let tags_json = serde_json::to_string(st.tags.as_deref().unwrap_or(&[]))?;
    tx.execute(
        "INSERT INTO subject_statuses (
            subject_key, subject_json, subject_repo_handle, review_state, comment,
            priority_score, mute_until, mute_reporting_until, last_reviewed_by,
            last_reviewed_at, last_reported_at, last_appealed_at, takendown, appealed,
            suspend_until, tags_json, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
         ON CONFLICT(subject_key) DO UPDATE SET
            subject_json = excluded.subject_json,
            subject_repo_handle = COALESCE(excluded.subject_repo_handle, subject_statuses.subject_repo_handle),
            review_state = excluded.review_state,
            comment = excluded.comment,
            priority_score = excluded.priority_score,
            mute_until = excluded.mute_until,
            mute_reporting_until = excluded.mute_reporting_until,
            last_reviewed_by = excluded.last_reviewed_by,
            last_reviewed_at = excluded.last_reviewed_at,
            last_reported_at = excluded.last_reported_at,
            last_appealed_at = excluded.last_appealed_at,
            takendown = excluded.takendown,
            appealed = excluded.appealed,
            suspend_until = excluded.suspend_until,
            tags_json = excluded.tags_json,
            updated_at = excluded.updated_at",
        params![
            subj_key,
            subject_json,
            st.subject_repo_handle.as_ref().map(|h| h.as_str()),
            review_state_to_str(st.review_state),
            st.comment.as_deref(),
            st.priority_score.map(i64::from),
            st.mute_until.as_ref().map(|d| d.as_str()),
            st.mute_reporting_until.as_ref().map(|d| d.as_str()),
            st.last_reviewed_by.as_ref().map(|d| d.as_str()),
            st.last_reviewed_at.as_ref().map(|d| d.as_str()),
            st.last_reported_at.as_ref().map(|d| d.as_str()),
            st.last_appealed_at.as_ref().map(|d| d.as_str()),
            i64::from(st.takendown.unwrap_or(false)),
            i64::from(st.appealed.unwrap_or(false)),
            st.suspend_until.as_ref().map(|d| d.as_str()),
            tags_json,
            st.created_at.as_str(),
            st.updated_at.as_str(),
        ],
    )?;
    Ok(())
}

fn decode_status_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<OzoneResult<(String, SubjectStatusView)>> {
    let id: i64 = row.get(0)?;
    let subj_key: String = row.get(1)?;
    let subject_json: String = row.get(2)?;
    let repo_handle: Option<String> = row.get(3)?;
    let review_state_s: String = row.get(4)?;
    let comment: Option<String> = row.get(5)?;
    let priority_score: Option<i64> = row.get(6)?;
    let mute_until: Option<String> = row.get(7)?;
    let mute_reporting_until: Option<String> = row.get(8)?;
    let last_reviewed_by: Option<String> = row.get(9)?;
    let last_reviewed_at: Option<String> = row.get(10)?;
    let last_reported_at: Option<String> = row.get(11)?;
    let last_appealed_at: Option<String> = row.get(12)?;
    let takendown_i: i64 = row.get(13)?;
    let appealed_i: i64 = row.get(14)?;
    let suspend_until: Option<String> = row.get(15)?;
    let tags_json: String = row.get(16)?;
    let created_at: String = row.get(17)?;
    let updated_at: String = row.get(18)?;

    let parsed = (|| -> OzoneResult<(String, SubjectStatusView)> {
        let subject: OzoneSubject = serde_json::from_str(&subject_json)?;
        let review_state = parse_review_state(&review_state_s).ok_or_else(|| {
            OzoneError::Internal(format!("invalid review_state '{review_state_s}'"))
        })?;
        let tags: Vec<String> = serde_json::from_str(&tags_json)?;
        let parse_opt_dt = |opt: Option<String>| -> OzoneResult<Option<Datetime>> {
            opt.map(|s| Datetime::parse(&s).map_err(OzoneError::from))
                .transpose()
        };
        Ok((
            subj_key,
            SubjectStatusView {
                id,
                subject,
                hosting: None,
                subject_blob_cids: None,
                subject_repo_handle: repo_handle.as_deref().and_then(|h| Handle::parse(h).ok()),
                updated_at: Datetime::parse(&updated_at)?,
                created_at: Datetime::parse(&created_at)?,
                review_state,
                comment,
                priority_score: priority_score.and_then(|v| u32::try_from(v).ok()),
                mute_until: parse_opt_dt(mute_until)?,
                mute_reporting_until: parse_opt_dt(mute_reporting_until)?,
                last_reviewed_by: last_reviewed_by
                    .map(|d| Did::parse(&d).map_err(OzoneError::from))
                    .transpose()?,
                last_reviewed_at: parse_opt_dt(last_reviewed_at)?,
                last_reported_at: parse_opt_dt(last_reported_at)?,
                last_appealed_at: parse_opt_dt(last_appealed_at)?,
                takendown: Some(takendown_i != 0),
                appealed: Some(appealed_i != 0),
                suspend_until: parse_opt_dt(suspend_until)?,
                tags: if tags.is_empty() { None } else { Some(tags) },
                account_stats: None,
                records_stats: None,
            },
        ))
    })();
    Ok(parsed)
}
