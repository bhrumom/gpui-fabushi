//! SQLite V67 persistence for Unified Fabushi AI Moderation, Visibility Controls,
//! Immutable Moderation Audits, and Reporter-Quota Community Content Reports.
//!
//! Covers all 10 publishable content domains (`Music`, `MiniApp`, `Game`, `Book`, `Product`,
//! `Moment`, `CommunityPost`, `CodeScene`, `MarketplaceApp`, `AutomationApp`) with atomic
//! target snapshot loading and atomic cross-domain takedown execution.

use chrono::Utc;
use fabushi_harness::moderation::{
    ModerationArtifactField, ModerationSubmission, compute_submission_content_sha256,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::{
    ContentReportDto, ContentReportsListResponse, ContentVisibility, ModerationAuditDto,
    ModerationAuditsListResponse, ModerationContentDomain, ModerationOutcomeStatus,
    ModerationVerdictDto, ReportReasonCategory,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use uuid::Uuid;

use crate::db::{ServerDatabase, SqliteResultExt};

/// Additive SQLite migration V67 adding visibility/moderation columns across all publishable
/// content tables plus immutable `content_moderation_audits` and `content_reports` tables.
pub const MIGRATION_V67_UNIFIED_AI_MODERATION: &str = r#"
ALTER TABLE fabushi_moments_posts ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE fabushi_moments_posts ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE fabushi_moments_posts ADD COLUMN moderation_summary TEXT;
ALTER TABLE fabushi_moments_posts ADD COLUMN moderation_model TEXT;
ALTER TABLE fabushi_moments_posts ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE fabushi_shop_goods ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE fabushi_shop_goods ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE fabushi_shop_goods ADD COLUMN moderation_summary TEXT;
ALTER TABLE fabushi_shop_goods ADD COLUMN moderation_model TEXT;
ALTER TABLE fabushi_shop_goods ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE fabushi_code_scenes ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE fabushi_code_scenes ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE fabushi_code_scenes ADD COLUMN moderation_summary TEXT;
ALTER TABLE fabushi_code_scenes ADD COLUMN moderation_model TEXT;
ALTER TABLE fabushi_code_scenes ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE fapp_packages ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE fapp_packages ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE fapp_packages ADD COLUMN moderation_summary TEXT;
ALTER TABLE fapp_packages ADD COLUMN moderation_model TEXT;
ALTER TABLE fapp_packages ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE marketplace_apps ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE marketplace_apps ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE marketplace_apps ADD COLUMN moderation_summary TEXT;
ALTER TABLE marketplace_apps ADD COLUMN moderation_model TEXT;
ALTER TABLE marketplace_apps ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE community_posts ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';
ALTER TABLE community_posts ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE community_posts ADD COLUMN moderation_summary TEXT;
ALTER TABLE community_posts ADD COLUMN moderation_model TEXT;
ALTER TABLE community_posts ADD COLUMN moderation_sha256 TEXT;

ALTER TABLE user_creations ADD COLUMN moderation_model TEXT;
ALTER TABLE user_creations ADD COLUMN moderation_verdict_json TEXT;

ALTER TABLE automation_apps ADD COLUMN moderation_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE automation_apps ADD COLUMN moderation_summary TEXT;
ALTER TABLE automation_apps ADD COLUMN moderation_model TEXT;
ALTER TABLE automation_apps ADD COLUMN moderation_sha256 TEXT;

CREATE TABLE IF NOT EXISTS content_moderation_audits (
    audit_id TEXT PRIMARY KEY,
    domain TEXT NOT NULL,
    target_id TEXT NOT NULL,
    mode TEXT NOT NULL,
    actor_user_id INTEGER NOT NULL,
    billed_user_id INTEGER NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'public',
    model_id TEXT NOT NULL,
    rubric_version TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    outcome TEXT NOT NULL,
    overall_score INTEGER NOT NULL DEFAULT 0,
    confidence REAL NOT NULL DEFAULT 0.0,
    summary_zh TEXT NOT NULL DEFAULT '',
    summary_en TEXT NOT NULL DEFAULT '',
    verdict_json TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_content_moderation_audits_actor
    ON content_moderation_audits(actor_user_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_content_moderation_audits_billed
    ON content_moderation_audits(billed_user_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_content_moderation_audits_target
    ON content_moderation_audits(domain, target_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS content_reports (
    report_id TEXT PRIMARY KEY,
    domain TEXT NOT NULL,
    target_id TEXT NOT NULL,
    target_title TEXT,
    reporter_user_id INTEGER NOT NULL,
    author_user_id INTEGER,
    reason_category TEXT NOT NULL,
    reason_detail TEXT NOT NULL DEFAULT '',
    evidence_urls_json TEXT NOT NULL DEFAULT '[]',
    content_sha256 TEXT NOT NULL,
    status TEXT NOT NULL,
    takedown_applied INTEGER NOT NULL DEFAULT 0,
    billed_model_id TEXT NOT NULL,
    verdict_json TEXT,
    audit_id TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_content_reports_dedup
    ON content_reports(domain, target_id, content_sha256, reporter_user_id);
CREATE INDEX IF NOT EXISTS idx_content_reports_reporter_time
    ON content_reports(reporter_user_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_content_reports_target_time
    ON content_reports(domain, target_id, created_at_ms DESC);
"#;

/// Input for persisting an immutable moderation audit row in `content_moderation_audits`.
#[derive(Debug, Clone)]
pub struct NewContentModerationAudit<'a> {
    pub domain: ModerationContentDomain,
    pub target_id: &'a str,
    pub mode: &'a str,
    pub actor_user_id: i64,
    pub billed_user_id: i64,
    pub visibility: ContentVisibility,
    pub verdict: &'a ModerationVerdictDto,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub created_at_ms: i64,
}

/// Input for persisting a completed reporter-quota report record in `content_reports`.
#[derive(Debug, Clone)]
pub struct NewContentReportRecord<'a> {
    pub report_id: &'a str,
    pub domain: ModerationContentDomain,
    pub target_id: &'a str,
    pub target_title: Option<&'a str>,
    pub reporter_user_id: i64,
    pub author_user_id: Option<i64>,
    pub reason_category: ReportReasonCategory,
    pub reason_detail: &'a str,
    pub evidence_urls: &'a [String],
    pub content_sha256: &'a str,
    pub status: ModerationOutcomeStatus,
    pub takedown_applied: bool,
    pub billed_model_id: &'a str,
    pub verdict: &'a ModerationVerdictDto,
    pub audit_id: Option<&'a str>,
    pub created_at_ms: i64,
    pub resolved_at_ms: i64,
}

/// Anti-abuse rate/dedup snapshot queried before invoking reporter-billed AI investigation.
#[derive(Debug, Clone, Default)]
pub struct ReporterRateState {
    pub duplicate_report_exists: bool,
    pub seconds_since_last_report: Option<i64>,
    pub reports_in_last_24h: u32,
}

/// Normalized target loaded from any of the 10 publishable content tables for AI report review.
#[derive(Debug, Clone)]
pub struct LoadedModerationTarget {
    pub domain: ModerationContentDomain,
    pub canonical_target_id: String,
    pub title: String,
    pub author_user_id: Option<i64>,
    pub visibility: ContentVisibility,
    pub already_taken_down: bool,
    pub content_sha256: String,
    pub submission: ModerationSubmission,
    pub creation_kind: Option<gpui_telegram_proto::CreationKind>,
}

/// Outcome of an atomic cross-domain takedown execution.
#[derive(Debug, Clone, Default)]
pub struct DomainTakedownOutcome {
    pub applied: bool,
    pub canonical_target_id: String,
    pub author_user_id: Option<i64>,
    pub creation_kind: Option<gpui_telegram_proto::CreationKind>,
    pub community_id: Option<String>,
}

fn push_non_empty_url(urls: &mut Vec<String>, raw: Option<&str>) {
    if let Some(u) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if !urls.iter().any(|existing| existing == u) {
            urls.push(u.to_string());
        }
    }
}

fn resolve_community_actor_owner_uid(conn: &Connection, actor_id: &str) -> Option<i64> {
    if let Some(uid_str) = actor_id.strip_prefix("u:").or_else(|| actor_id.strip_prefix("user:")) {
        if let Ok(uid) = uid_str.parse::<i64>() {
            if uid > 0 {
                return Some(uid);
            }
        }
    }
    conn.query_row(
        "SELECT COALESCE(NULLIF(linked_user_id, 0), NULLIF(owner_user_id, 0))
         FROM community_actors WHERE actor_id = ?1",
        params![actor_id],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
    .filter(|&uid| uid > 0)
}

fn load_creation_target_conn(
    conn: &Connection,
    domain: ModerationContentDomain,
    target_id: &str,
) -> Result<Option<LoadedModerationTarget>> {
    let row = conn
        .query_row(
            "SELECT creation_id, owner_user_id, kind, title, subtitle, summary,
                    author_display_name, language, genres_json, tags_json, payload_json,
                    review_status, visibility, deleted_at_ms,
                    has_live_published_version, published_visibility, published_snapshot_json
             FROM user_creations
             WHERE creation_id = ?1",
            params![target_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, Option<i64>>(13)?,
                    r.get::<_, i64>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                ))
            },
        )
        .optional()
        .map_db()?;
    let Some((
        creation_id,
        owner_user_id,
        kind_str,
        draft_title,
        draft_subtitle,
        draft_summary,
        draft_author_name,
        draft_language,
        draft_genres_json,
        draft_tags_json,
        draft_payload_json,
        review_status,
        vis_str,
        deleted_at_ms,
        has_live_published,
        published_vis_str,
        published_snapshot_json,
    )) = row
    else {
        return Ok(None);
    };

    let creation_kind = gpui_telegram_proto::CreationKind::parse(&kind_str);
    let effective_vis_str = if has_live_published != 0 {
        published_vis_str.as_deref().unwrap_or(vis_str.as_str())
    } else {
        vis_str.as_str()
    };
    let visibility = if effective_vis_str.eq_ignore_ascii_case("private") {
        ContentVisibility::Private
    } else {
        ContentVisibility::Public
    };
    let already_taken_down = deleted_at_ms.is_some()
        || review_status.eq_ignore_ascii_case("suspended")
        || (has_live_published == 0 && !review_status.eq_ignore_ascii_case("published"));
    let effective_domain = match creation_kind {
        Some(gpui_telegram_proto::CreationKind::Music) => ModerationContentDomain::Music,
        Some(gpui_telegram_proto::CreationKind::Book) => ModerationContentDomain::Book,
        Some(gpui_telegram_proto::CreationKind::Game) => ModerationContentDomain::Game,
        Some(gpui_telegram_proto::CreationKind::App) => ModerationContentDomain::MiniApp,
        None => domain,
    };

    // Anti-draft-spoofing: whenever a live published snapshot exists, audit the EXACT
    // `published_snapshot_json` served publicly in `public_catalog_entries`, never mutable draft columns.
    let live_snap: Option<gpui_telegram_proto::creations::UserCreationDto> =
        if has_live_published != 0 {
            published_snapshot_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
        } else {
            None
        };

    let (title, subtitle, summary, author_name, language, genres_json, tags_json, payload_json, urls) =
        if let Some(ref snap) = live_snap {
            let p_json = serde_json::to_string(&snap.payload).unwrap_or(draft_payload_json.clone());
            let g_json = serde_json::to_string(&snap.genres).unwrap_or(draft_genres_json.clone());
            let t_json = serde_json::to_string(&snap.tags).unwrap_or(draft_tags_json.clone());
            let mut snap_urls = Vec::new();
            if let gpui_telegram_proto::creations::CreationPayload::App(ref app) = snap.payload {
                if let Some(ref linked) = app.linked_miniapp {
                    push_non_empty_url(&mut snap_urls, linked.web_url.as_deref());
                }
            }
            (
                snap.title.clone(),
                snap.subtitle.clone(),
                snap.summary.clone(),
                snap.author_display_name.clone(),
                snap.language.clone(),
                g_json,
                t_json,
                p_json,
                snap_urls,
            )
        } else {
            (
                draft_title,
                draft_subtitle,
                draft_summary,
                draft_author_name,
                draft_language,
                draft_genres_json,
                draft_tags_json,
                draft_payload_json,
                Vec::new(),
            )
        };

    let payload_snippet: String = payload_json.chars().take(24_000).collect();
    let submission = ModerationSubmission {
        domain: effective_domain,
        target_id: creation_id.clone(),
        visibility,
        author_user_id: (owner_user_id > 0).then_some(owner_user_id),
        title: title.clone(),
        summary_or_body: if subtitle.trim().is_empty() {
            summary.clone()
        } else {
            format!("{subtitle}\n\n{summary}")
        },
        urls,
        artifacts: vec![ModerationArtifactField {
            name: format!("{kind_str}_payload.json"),
            content: payload_snippet,
        }],
        metadata_json: Some(json!({
            "kind": kind_str,
            "author_display_name": author_name,
            "language": language,
            "genres": genres_json,
            "tags": tags_json,
            "audited_live_snapshot": live_snap.is_some(),
        })),
    };
    let content_sha256 = compute_submission_content_sha256(&submission);
    Ok(Some(LoadedModerationTarget {
        domain: effective_domain,
        canonical_target_id: creation_id,
        title,
        author_user_id: (owner_user_id > 0).then_some(owner_user_id),
        visibility,
        already_taken_down,
        content_sha256,
        submission,
        creation_kind,
    }))
}

fn load_fapp_target_conn(
    conn: &Connection,
    domain: ModerationContentDomain,
    target_id: &str,
) -> Result<Option<LoadedModerationTarget>> {
    let row = conn
        .query_row(
            "SELECT app_id, version, slug, title, description, category, distribution_kind,
                    launch_url, canonical_origin, status, manifest_json, publisher_user_id,
                    visibility, moderation_status, package_bytes
             FROM fapp_packages
             WHERE app_id = ?1 OR slug = ?1
             ORDER BY published_at_ms DESC, id DESC
             LIMIT 1",
            params![target_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, Vec<u8>>(14)?,
                ))
            },
        )
        .optional()
        .map_db()?;
    let Some((
        app_id,
        version,
        slug,
        title,
        description,
        category,
        distribution_kind,
        launch_url,
        canonical_origin,
        status,
        manifest_json,
        publisher_user_id,
        vis_str,
        mod_status,
        package_bytes,
    )) = row
    else {
        return Ok(None);
    };

    let visibility = ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public);
    let already_taken_down = !status.eq_ignore_ascii_case("published")
        || mod_status.eq_ignore_ascii_case("taken_down");
    let effective_domain = if category.eq_ignore_ascii_case("game")
        || domain == ModerationContentDomain::Game
    {
        ModerationContentDomain::Game
    } else {
        ModerationContentDomain::MiniApp
    };

    let mut urls = Vec::new();
    push_non_empty_url(&mut urls, launch_url.as_deref());
    push_non_empty_url(&mut urls, canonical_origin.as_deref());
    let manifest_snippet: String = manifest_json.chars().take(16_000).collect();
    let mut artifacts = vec![ModerationArtifactField {
        name: "manifest.json".to_string(),
        content: manifest_snippet,
    }];
    artifacts.extend(crate::routes::moderation::extract_fapp_archive_code_artifacts(
        &package_bytes,
    ));

    let submission = ModerationSubmission {
        domain: effective_domain,
        target_id: app_id.clone(),
        visibility,
        author_user_id: (publisher_user_id > 0).then_some(publisher_user_id),
        title: title.clone(),
        summary_or_body: description.clone(),
        urls,
        artifacts,
        metadata_json: Some(json!({
            "app_id": app_id,
            "slug": slug,
            "version": version,
            "category": category,
            "distribution_kind": distribution_kind,
        })),
    };
    let content_sha256 = compute_submission_content_sha256(&submission);
    Ok(Some(LoadedModerationTarget {
        domain: effective_domain,
        canonical_target_id: app_id,
        title,
        author_user_id: (publisher_user_id > 0).then_some(publisher_user_id),
        visibility,
        already_taken_down,
        content_sha256,
        submission,
        creation_kind: None,
    }))
}

impl ServerDatabase {
    /// Records an immutable moderation audit entry in `content_moderation_audits` and returns `audit_id`.
    pub fn insert_content_moderation_audit(
        &self,
        entry: &NewContentModerationAudit<'_>,
    ) -> Result<String> {
        let audit_id = format!("maud_{}", Uuid::new_v4().simple());
        let verdict_json = serde_json::to_string(entry.verdict).map_err(|e| {
            TelegramError::Database(format!("Failed to serialize moderation verdict: {e}"))
        })?;
        self.pool.with_writer(|conn| {
            conn.execute(
                "INSERT INTO content_moderation_audits (
                    audit_id, domain, target_id, mode, actor_user_id, billed_user_id,
                    visibility, model_id, rubric_version, content_sha256, outcome,
                    overall_score, confidence, summary_zh, summary_en, verdict_json,
                    input_tokens, output_tokens, created_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11,
                    ?12, ?13, ?14, ?15, ?16,
                    ?17, ?18, ?19
                 )",
                params![
                    audit_id,
                    entry.domain.as_str(),
                    entry.target_id,
                    entry.mode,
                    entry.actor_user_id,
                    entry.billed_user_id,
                    entry.visibility.as_str(),
                    entry.verdict.model_id,
                    entry.verdict.rubric_version,
                    entry.verdict.content_sha256,
                    entry.verdict.outcome.as_str(),
                    i64::from(entry.verdict.overall_score),
                    f64::from(entry.verdict.confidence),
                    entry.verdict.summary_zh,
                    entry.verdict.summary_en,
                    verdict_json,
                    entry.input_tokens as i64,
                    entry.output_tokens as i64,
                    entry.created_at_ms,
                ],
            )
            .map_db()?;
            Ok(audit_id)
        })
    }

    /// Lists moderation audits belonging to `user_id` (as actor or billed user), newest first.
    pub fn list_my_content_moderation_audits(
        &self,
        user_id: i64,
        limit: usize,
    ) -> Result<ModerationAuditsListResponse> {
        let clamped = limit.clamp(1, 200) as i64;
        self.pool.with_reader(|conn| {
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM content_moderation_audits
                     WHERE actor_user_id = ?1 OR billed_user_id = ?1",
                    params![user_id],
                    |r| r.get(0),
                )
                .map_db()?;
            let mut stmt = conn
                .prepare(
                    "SELECT audit_id, domain, target_id, mode, actor_user_id, billed_user_id,
                            visibility, model_id, content_sha256, outcome, overall_score,
                            confidence, summary_zh, summary_en, verdict_json, created_at_ms
                     FROM content_moderation_audits
                     WHERE actor_user_id = ?1 OR billed_user_id = ?1
                     ORDER BY created_at_ms DESC, audit_id DESC
                     LIMIT ?2",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![user_id, clamped], |r| {
                    let domain_str: String = r.get(1)?;
                    let vis_str: String = r.get(6)?;
                    let outcome_str: String = r.get(9)?;
                    let score_i: i64 = r.get(10)?;
                    let conf_f: f64 = r.get(11)?;
                    let verdict_raw: String = r.get(14)?;
                    let verdict = serde_json::from_str::<ModerationVerdictDto>(&verdict_raw).ok();
                    Ok(ModerationAuditDto {
                        audit_id: r.get(0)?,
                        domain: ModerationContentDomain::parse(&domain_str)
                            .unwrap_or(ModerationContentDomain::Moment),
                        target_id: r.get(2)?,
                        mode: r.get(3)?,
                        actor_user_id: r.get(4)?,
                        billed_user_id: r.get(5)?,
                        visibility: ContentVisibility::parse(&vis_str)
                            .unwrap_or(ContentVisibility::Public),
                        model_id: r.get(7)?,
                        content_sha256: r.get(8)?,
                        outcome: ModerationOutcomeStatus::parse(&outcome_str)
                            .unwrap_or(ModerationOutcomeStatus::Rejected),
                        overall_score: score_i.clamp(0, 100) as u8,
                        confidence: conf_f as f32,
                        summary_zh: r.get(12)?,
                        summary_en: r.get(13)?,
                        verdict,
                        created_at_ms: r.get(15)?,
                    })
                })
                .map_db()?;
            let mut audits = Vec::new();
            for row in rows {
                audits.push(row.map_db()?);
            }
            Ok(ModerationAuditsListResponse {
                audits,
                total: total.max(0) as usize,
            })
        })
    }

    /// Queries anti-abuse dedup, cooldown, and 24h count for `reporter_user_id`.
    pub fn check_reporter_rate_and_dedup(
        &self,
        domain: ModerationContentDomain,
        target_id: &str,
        content_sha256: &str,
        reporter_user_id: i64,
        now_ms: i64,
    ) -> Result<ReporterRateState> {
        let day_ago_ms = now_ms.saturating_sub(24 * 3_600_000);
        self.pool.with_reader(|conn| {
            let duplicate: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM content_reports
                        WHERE domain = ?1 AND target_id = ?2
                          AND content_sha256 = ?3 AND reporter_user_id = ?4
                        LIMIT 1
                    )",
                    params![domain.as_str(), target_id, content_sha256, reporter_user_id],
                    |r| r.get(0),
                )
                .map_db()?;
            let last_ms: Option<i64> = conn
                .query_row(
                    "SELECT MAX(created_at_ms) FROM content_reports WHERE reporter_user_id = ?1",
                    params![reporter_user_id],
                    |r| r.get(0),
                )
                .map_db()?;
            let count_24h: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM content_reports
                     WHERE reporter_user_id = ?1 AND created_at_ms >= ?2",
                    params![reporter_user_id, day_ago_ms],
                    |r| r.get(0),
                )
                .map_db()?;
            let seconds_since_last_report =
                last_ms.map(|ts| now_ms.saturating_sub(ts).max(0) / 1000);
            Ok(ReporterRateState {
                duplicate_report_exists: duplicate,
                seconds_since_last_report,
                reports_in_last_24h: count_24h.max(0) as u32,
            })
        })
    }

    /// Persists a completed community report record into `content_reports`.
    pub fn insert_content_report(
        &self,
        record: &NewContentReportRecord<'_>,
    ) -> Result<ContentReportDto> {
        let evidence_json = serde_json::to_string(record.evidence_urls)
            .unwrap_or_else(|_| "[]".to_string());
        let verdict_json = serde_json::to_string(record.verdict).map_err(|e| {
            TelegramError::Database(format!("Failed to serialize report verdict: {e}"))
        })?;
        self.pool.with_writer(|conn| {
            conn.execute(
                "INSERT INTO content_reports (
                    report_id, domain, target_id, target_title, reporter_user_id,
                    author_user_id, reason_category, reason_detail, evidence_urls_json,
                    content_sha256, status, takedown_applied, billed_model_id,
                    verdict_json, audit_id, created_at_ms, resolved_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17
                 )",
                params![
                    record.report_id,
                    record.domain.as_str(),
                    record.target_id,
                    record.target_title,
                    record.reporter_user_id,
                    record.author_user_id,
                    record.reason_category.as_str(),
                    record.reason_detail,
                    evidence_json,
                    record.content_sha256,
                    record.status.as_str(),
                    if record.takedown_applied { 1i64 } else { 0i64 },
                    record.billed_model_id,
                    verdict_json,
                    record.audit_id,
                    record.created_at_ms,
                    record.resolved_at_ms,
                ],
            )
            .map_db()?;
            Ok(ContentReportDto {
                report_id: record.report_id.to_string(),
                domain: record.domain,
                target_id: record.target_id.to_string(),
                target_title: record.target_title.map(str::to_string),
                reporter_user_id: record.reporter_user_id,
                author_user_id: record.author_user_id,
                reason_category: record.reason_category,
                reason_detail: record.reason_detail.to_string(),
                content_sha256: record.content_sha256.to_string(),
                status: record.status,
                takedown_applied: record.takedown_applied,
                billed_model_id: record.billed_model_id.to_string(),
                verdict: Some(record.verdict.clone()),
                created_at_ms: record.created_at_ms,
                resolved_at_ms: Some(record.resolved_at_ms),
            })
        })
    }

    /// Lists content reports filed by `reporter_user_id`, newest first.
    pub fn list_my_content_reports(
        &self,
        reporter_user_id: i64,
        limit: usize,
    ) -> Result<ContentReportsListResponse> {
        let clamped = limit.clamp(1, 200) as i64;
        self.pool.with_reader(|conn| {
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM content_reports WHERE reporter_user_id = ?1",
                    params![reporter_user_id],
                    |r| r.get(0),
                )
                .map_db()?;
            let mut stmt = conn
                .prepare(
                    "SELECT report_id, domain, target_id, target_title, reporter_user_id,
                            author_user_id, reason_category, reason_detail, content_sha256,
                            status, takedown_applied, billed_model_id, verdict_json,
                            created_at_ms, resolved_at_ms
                     FROM content_reports
                     WHERE reporter_user_id = ?1
                     ORDER BY created_at_ms DESC, report_id DESC
                     LIMIT ?2",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![reporter_user_id, clamped], |r| {
                    let domain_str: String = r.get(1)?;
                    let reason_str: String = r.get(6)?;
                    let status_str: String = r.get(9)?;
                    let takedown_i: i64 = r.get(10)?;
                    let verdict_raw: Option<String> = r.get(12)?;
                    let verdict = verdict_raw
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<ModerationVerdictDto>(s).ok());
                    Ok(ContentReportDto {
                        report_id: r.get(0)?,
                        domain: ModerationContentDomain::parse(&domain_str)
                            .unwrap_or(ModerationContentDomain::Moment),
                        target_id: r.get(2)?,
                        target_title: r.get(3)?,
                        reporter_user_id: r.get(4)?,
                        author_user_id: r.get(5)?,
                        reason_category: ReportReasonCategory::parse(&reason_str)
                            .unwrap_or(ReportReasonCategory::Other),
                        reason_detail: r.get(7)?,
                        content_sha256: r.get(8)?,
                        status: ModerationOutcomeStatus::parse(&status_str)
                            .unwrap_or(ModerationOutcomeStatus::DismissedNoViolation),
                        takedown_applied: takedown_i != 0,
                        billed_model_id: r.get(11)?,
                        verdict,
                        created_at_ms: r.get(13)?,
                        resolved_at_ms: r.get(14)?,
                    })
                })
                .map_db()?;
            let mut reports = Vec::new();
            for row in rows {
                reports.push(row.map_db()?);
            }
            Ok(ContentReportsListResponse {
                reports,
                total: total.max(0) as usize,
            })
        })
    }

    /// Loads a normalized moderation target snapshot across ALL 10 publishable content domains.
    pub fn load_domain_moderation_target(
        &self,
        domain: ModerationContentDomain,
        target_id: &str,
    ) -> Result<Option<LoadedModerationTarget>> {
        let tid = target_id.trim();
        if tid.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| match domain {
            ModerationContentDomain::Music | ModerationContentDomain::Book => {
                load_creation_target_conn(conn, domain, tid)
            }
            ModerationContentDomain::Game => {
                if let Some(found) = load_creation_target_conn(conn, domain, tid)? {
                    return Ok(Some(found));
                }
                load_fapp_target_conn(conn, domain, tid)
            }
            ModerationContentDomain::MiniApp => {
                if let Some(found) = load_fapp_target_conn(conn, domain, tid)? {
                    return Ok(Some(found));
                }
                load_creation_target_conn(conn, domain, tid)
            }
            ModerationContentDomain::Product => {
                let row = conn
                    .query_row(
                        "SELECT id, owner_user_id, seller_name, title, description, price_cents,
                                currency, stock, status, category, cover_image_url, images_json,
                                deleted_at_ms, visibility, moderation_status
                         FROM fabushi_shop_goods WHERE id = ?1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, String>(8)?,
                                r.get::<_, String>(9)?,
                                r.get::<_, Option<String>>(10)?,
                                r.get::<_, String>(11)?,
                                r.get::<_, Option<i64>>(12)?,
                                r.get::<_, String>(13)?,
                                r.get::<_, String>(14)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    id,
                    owner_user_id,
                    seller_name,
                    title,
                    description,
                    price_cents,
                    currency,
                    stock,
                    status,
                    category,
                    cover_image_url,
                    images_json,
                    deleted_at_ms,
                    vis_str,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility =
                    ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public);
                let already_taken_down = deleted_at_ms.is_some()
                    || matches!(status.as_str(), "off_shelf" | "draft")
                    || mod_status.eq_ignore_ascii_case("taken_down");
                let mut urls = Vec::new();
                push_non_empty_url(&mut urls, cover_image_url.as_deref());
                if let Ok(imgs) = serde_json::from_str::<Vec<String>>(&images_json) {
                    for u in imgs {
                        push_non_empty_url(&mut urls, Some(&u));
                    }
                }
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::Product,
                    target_id: id.clone(),
                    visibility,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    title: title.clone(),
                    summary_or_body: description.clone(),
                    urls,
                    artifacts: vec![ModerationArtifactField {
                        name: "shop_goods_listing.json".to_string(),
                        content: json!({
                            "seller_name": seller_name,
                            "price_cents": price_cents,
                            "currency": currency,
                            "stock": stock,
                            "category": category,
                            "status": status,
                        })
                        .to_string(),
                    }],
                    metadata_json: Some(json!({
                        "category": category,
                        "price_cents": price_cents,
                        "currency": currency,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::Product,
                    canonical_target_id: id,
                    title,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
            ModerationContentDomain::Moment => {
                let row = conn
                    .query_row(
                        "SELECT id, owner_user_id, author_id, author_name, title, body,
                                media_json, tags_json, source_origin, deleted_at_ms,
                                visibility, moderation_status
                         FROM fabushi_moments_posts WHERE id = ?1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, String>(7)?,
                                r.get::<_, String>(8)?,
                                r.get::<_, Option<i64>>(9)?,
                                r.get::<_, String>(10)?,
                                r.get::<_, String>(11)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    id,
                    owner_user_id,
                    author_id,
                    author_name,
                    title,
                    body,
                    media_json,
                    tags_json,
                    source_origin,
                    deleted_at_ms,
                    vis_str,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility = if source_origin == "bot_autonomous"
                    || author_id.starts_with("bot:777000:u:")
                {
                    ContentVisibility::Private
                } else {
                    ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public)
                };
                let already_taken_down = deleted_at_ms.is_some()
                    || mod_status.eq_ignore_ascii_case("taken_down");
                let mut urls = Vec::new();
                if let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&media_json) {
                    for item in items {
                        push_non_empty_url(&mut urls, item.get("url").and_then(|v| v.as_str()));
                    }
                }
                let display_title = if title.trim().is_empty() {
                    body.chars().take(60).collect::<String>()
                } else {
                    title.clone()
                };
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::Moment,
                    target_id: id.clone(),
                    visibility,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    title: display_title.clone(),
                    summary_or_body: body,
                    urls,
                    artifacts: vec![ModerationArtifactField {
                        name: "tags.json".to_string(),
                        content: tags_json,
                    }],
                    metadata_json: Some(json!({
                        "author_id": author_id,
                        "author_name": author_name,
                        "source_origin": source_origin,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::Moment,
                    canonical_target_id: id,
                    title: display_title,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
            ModerationContentDomain::CommunityPost => {
                let row = conn
                    .query_row(
                        "SELECT post_id, author_actor_id, title, body_markdown, link_url,
                                media_json, status, is_removed, visibility, moderation_status
                         FROM community_posts WHERE post_id = ?1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<String>>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, Option<String>>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, String>(8)?,
                                r.get::<_, String>(9)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    post_id,
                    author_actor_id,
                    title_opt,
                    body_markdown,
                    link_url,
                    media_json,
                    status,
                    is_removed,
                    vis_str,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility = if status != "published" {
                    ContentVisibility::Private
                } else {
                    ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public)
                };
                let already_taken_down = status == "deleted"
                    || is_removed != 0
                    || mod_status.eq_ignore_ascii_case("taken_down");
                let author_user_id = resolve_community_actor_owner_uid(conn, &author_actor_id);
                let mut urls = Vec::new();
                push_non_empty_url(&mut urls, link_url.as_deref());
                let display_title = title_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| body_markdown.chars().take(60).collect());
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::CommunityPost,
                    target_id: post_id.clone(),
                    visibility,
                    author_user_id,
                    title: display_title.clone(),
                    summary_or_body: body_markdown,
                    urls,
                    artifacts: vec![ModerationArtifactField {
                        name: "media.json".to_string(),
                        content: media_json,
                    }],
                    metadata_json: Some(json!({
                        "author_actor_id": author_actor_id,
                        "status": status,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::CommunityPost,
                    canonical_target_id: post_id,
                    title: display_title,
                    author_user_id,
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
            ModerationContentDomain::CodeScene => {
                let row = conn
                    .query_row(
                        "SELECT id, slug, owner_user_id, title, subtitle, description,
                                html_bundle, source_repo_url, video_url, cover_image_url,
                                tags_json, deleted_at_ms, visibility, moderation_status
                         FROM fabushi_code_scenes
                         WHERE id = ?1 OR slug = ?1
                         LIMIT 1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, Option<String>>(7)?,
                                r.get::<_, Option<String>>(8)?,
                                r.get::<_, Option<String>>(9)?,
                                r.get::<_, String>(10)?,
                                r.get::<_, Option<i64>>(11)?,
                                r.get::<_, String>(12)?,
                                r.get::<_, String>(13)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    id,
                    slug,
                    owner_user_id,
                    title,
                    subtitle,
                    description,
                    html_bundle,
                    source_repo_url,
                    video_url,
                    cover_image_url,
                    tags_json,
                    deleted_at_ms,
                    vis_str,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility =
                    ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public);
                let already_taken_down = deleted_at_ms.is_some()
                    || mod_status.eq_ignore_ascii_case("taken_down");
                let mut urls = Vec::new();
                push_non_empty_url(&mut urls, source_repo_url.as_deref());
                push_non_empty_url(&mut urls, video_url.as_deref());
                push_non_empty_url(&mut urls, cover_image_url.as_deref());
                let html_snippet: String = html_bundle.chars().take(24_000).collect();
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::CodeScene,
                    target_id: id.clone(),
                    visibility,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    title: title.clone(),
                    summary_or_body: if subtitle.trim().is_empty() {
                        description.clone()
                    } else {
                        format!("{subtitle}\n\n{description}")
                    },
                    urls,
                    artifacts: vec![ModerationArtifactField {
                        name: "scene.html".to_string(),
                        content: html_snippet,
                    }],
                    metadata_json: Some(json!({
                        "slug": slug,
                        "tags": tags_json,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::CodeScene,
                    canonical_target_id: id,
                    title,
                    author_user_id: (owner_user_id > 0).then_some(owner_user_id),
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
            ModerationContentDomain::MarketplaceApp => {
                let row = conn
                    .query_row(
                        "SELECT app_id, slug, name, tagline, description, category, website_url,
                                transport, url, command, args_json, publisher_user_id,
                                visibility, moderation_status
                         FROM marketplace_apps
                         WHERE app_id = ?1 OR slug = ?1
                         LIMIT 1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, Option<String>>(6)?,
                                r.get::<_, String>(7)?,
                                r.get::<_, Option<String>>(8)?,
                                r.get::<_, Option<String>>(9)?,
                                r.get::<_, String>(10)?,
                                r.get::<_, Option<i64>>(11)?,
                                r.get::<_, String>(12)?,
                                r.get::<_, String>(13)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    app_id,
                    slug,
                    name,
                    tagline,
                    description,
                    category,
                    website_url,
                    transport,
                    url,
                    command,
                    args_json,
                    publisher_user_id,
                    vis_str,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility =
                    ContentVisibility::parse(&vis_str).unwrap_or(ContentVisibility::Public);
                let already_taken_down = mod_status.eq_ignore_ascii_case("taken_down");
                let mut urls = Vec::new();
                push_non_empty_url(&mut urls, website_url.as_deref());
                push_non_empty_url(&mut urls, url.as_deref());
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::MarketplaceApp,
                    target_id: app_id.clone(),
                    visibility,
                    author_user_id: publisher_user_id.filter(|&uid| uid > 0),
                    title: name.clone(),
                    summary_or_body: format!("{tagline}\n\n{description}"),
                    urls,
                    artifacts: vec![ModerationArtifactField {
                        name: "mcp_config.json".to_string(),
                        content: json!({
                            "transport": transport,
                            "url": url,
                            "command": command,
                            "args_json": args_json,
                        })
                        .to_string(),
                    }],
                    metadata_json: Some(json!({
                        "slug": slug,
                        "category": category,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::MarketplaceApp,
                    canonical_target_id: app_id,
                    title: name,
                    author_user_id: publisher_user_id.filter(|&uid| uid > 0),
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
            ModerationContentDomain::AutomationApp => {
                let row = conn
                    .query_row(
                        "SELECT app_id, slug, author_user_id, name, description, category,
                                target_domains_json, manifest_json, is_published, moderation_status
                         FROM automation_apps
                         WHERE app_id = ?1 OR slug = ?1
                         LIMIT 1",
                        params![tid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, String>(7)?,
                                r.get::<_, i64>(8)?,
                                r.get::<_, String>(9)?,
                            ))
                        },
                    )
                    .optional()
                    .map_db()?;
                let Some((
                    app_id,
                    slug,
                    author_user_id,
                    name,
                    description,
                    category,
                    target_domains_json,
                    manifest_json,
                    is_published,
                    mod_status,
                )) = row
                else {
                    return Ok(None);
                };
                let visibility = if is_published != 0 {
                    ContentVisibility::Public
                } else {
                    ContentVisibility::Private
                };
                let already_taken_down =
                    is_published == 0 || mod_status.eq_ignore_ascii_case("taken_down");
                let manifest_snippet: String = manifest_json.chars().take(24_000).collect();
                let submission = ModerationSubmission {
                    domain: ModerationContentDomain::AutomationApp,
                    target_id: app_id.clone(),
                    visibility,
                    author_user_id: (author_user_id > 0).then_some(author_user_id),
                    title: name.clone(),
                    summary_or_body: description.clone(),
                    urls: Vec::new(),
                    artifacts: vec![ModerationArtifactField {
                        name: "automation_manifest.json".to_string(),
                        content: manifest_snippet,
                    }],
                    metadata_json: Some(json!({
                        "slug": slug,
                        "category": category,
                        "target_domains": target_domains_json,
                    })),
                };
                let content_sha256 = compute_submission_content_sha256(&submission);
                Ok(Some(LoadedModerationTarget {
                    domain: ModerationContentDomain::AutomationApp,
                    canonical_target_id: app_id,
                    title: name,
                    author_user_id: (author_user_id > 0).then_some(author_user_id),
                    visibility,
                    already_taken_down,
                    content_sha256,
                    submission,
                    creation_kind: None,
                }))
            }
        })
    }

    /// Atomically takes down / delists a confirmed violating public item across ALL 10 domains.
    pub fn apply_domain_takedown(
        &self,
        domain: ModerationContentDomain,
        target_id: &str,
        report_id: &str,
        verdict: &ModerationVerdictDto,
        now_ms: i64,
    ) -> Result<DomainTakedownOutcome> {
        let tid = target_id.trim();
        let reason_summary = if verdict.summary_zh.trim().is_empty() {
            verdict.summary_en.clone()
        } else {
            verdict.summary_zh.clone()
        };
        let verdict_json = serde_json::to_string(verdict).unwrap_or_else(|_| "{}".to_string());
        let now_rfc3339 = Utc::now().to_rfc3339();

        self.pool.with_transaction(|tx| {
            let mut out = DomainTakedownOutcome {
                applied: false,
                canonical_target_id: tid.to_string(),
                author_user_id: None,
                creation_kind: None,
                community_id: None,
            };

            let try_takedown_creation = |tx: &rusqlite::Transaction<'_>, cid: &str| -> Result<Option<(i64, Option<gpui_telegram_proto::CreationKind>)>> {
                let row: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT owner_user_id, kind FROM user_creations WHERE creation_id = ?1",
                        params![cid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_db()?;
                let Some((owner_uid, kind_str)) = row else {
                    return Ok(None);
                };
                tx.execute(
                    "UPDATE user_creations
                     SET review_status = 'unpublished',
                         visibility = 'private',
                         has_live_published_version = 0,
                         rejection_reason = ?1,
                         review_notes = ?2,
                         moderation_model = ?3,
                         moderation_verdict_json = ?4,
                         updated_at_ms = ?5,
                         cloud_revision = cloud_revision + 1
                     WHERE creation_id = ?6",
                    params![
                        reason_summary,
                        format!("Taken down by official AI reviewer (report {report_id})"),
                        verdict.model_id,
                        verdict_json,
                        now_ms,
                        cid,
                    ],
                )
                .map_db()?;
                tx.execute(
                    "DELETE FROM public_catalog_entries WHERE creation_id = ?1",
                    params![cid],
                )
                .map_db()?;
                tx.execute(
                    "DELETE FROM creation_public_assets WHERE creation_id = ?1",
                    params![cid],
                )
                .map_db()?;
                Ok(Some((owner_uid, gpui_telegram_proto::CreationKind::parse(&kind_str))))
            };

            let try_takedown_fapp = |tx: &rusqlite::Transaction<'_>, app_key: &str| -> Result<Option<(String, i64)>> {
                let row: Option<(String, i64)> = tx
                    .query_row(
                        "SELECT app_id, publisher_user_id FROM fapp_packages
                         WHERE app_id = ?1 OR slug = ?1
                         ORDER BY published_at_ms DESC, id DESC LIMIT 1",
                        params![app_key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_db()?;
                let Some((canonical_app_id, pub_uid)) = row else {
                    return Ok(None);
                };
                tx.execute(
                    "UPDATE fapp_packages
                     SET status = 'suspended',
                         moderation_status = 'taken_down',
                         moderation_summary = ?1,
                         moderation_model = ?2,
                         moderation_sha256 = ?3,
                         review_notes = ?4,
                         updated_at = ?5
                     WHERE app_id = ?6",
                    params![
                        reason_summary,
                        verdict.model_id,
                        verdict.content_sha256,
                        format!("Taken down by official AI reviewer (report {report_id})"),
                        now_rfc3339,
                        canonical_app_id,
                    ],
                )
                .map_db()?;
                Ok(Some((canonical_app_id, pub_uid)))
            };

            match domain {
                ModerationContentDomain::Music | ModerationContentDomain::Book => {
                    if let Some((owner_uid, kind)) = try_takedown_creation(tx, tid)? {
                        out.applied = true;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                        out.creation_kind = kind;
                    }
                }
                ModerationContentDomain::Game => {
                    if let Some((owner_uid, kind)) = try_takedown_creation(tx, tid)? {
                        out.applied = true;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                        out.creation_kind = kind;
                    } else if let Some((app_id, pub_uid)) = try_takedown_fapp(tx, tid)? {
                        out.applied = true;
                        out.canonical_target_id = app_id;
                        out.author_user_id = (pub_uid > 0).then_some(pub_uid);
                    }
                }
                ModerationContentDomain::MiniApp => {
                    if let Some((app_id, pub_uid)) = try_takedown_fapp(tx, tid)? {
                        out.applied = true;
                        out.canonical_target_id = app_id;
                        out.author_user_id = (pub_uid > 0).then_some(pub_uid);
                    } else if let Some((owner_uid, kind)) = try_takedown_creation(tx, tid)? {
                        out.applied = true;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                        out.creation_kind = kind;
                    }
                }
                ModerationContentDomain::Product => {
                    let owner: Option<i64> = tx
                        .query_row(
                            "SELECT owner_user_id FROM fabushi_shop_goods WHERE id = ?1",
                            params![tid],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_db()?;
                    if let Some(owner_uid) = owner {
                        tx.execute(
                            "UPDATE fabushi_shop_goods
                             SET status = 'off_shelf',
                                 moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 updated_at_ms = ?4
                             WHERE id = ?5",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                now_ms,
                                tid,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                    }
                }
                ModerationContentDomain::Moment => {
                    let owner: Option<i64> = tx
                        .query_row(
                            "SELECT owner_user_id FROM fabushi_moments_posts WHERE id = ?1",
                            params![tid],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_db()?;
                    if let Some(owner_uid) = owner {
                        tx.execute(
                            "UPDATE fabushi_moments_posts
                             SET moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 deleted_at_ms = COALESCE(deleted_at_ms, ?4),
                                 updated_at_ms = ?4
                             WHERE id = ?5",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                now_ms,
                                tid,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                    }
                }
                ModerationContentDomain::CommunityPost => {
                    let row: Option<(String, Option<String>)> = tx
                        .query_row(
                            "SELECT author_actor_id, community_id FROM community_posts WHERE post_id = ?1",
                            params![tid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_db()?;
                    if let Some((actor_id, comm_id)) = row {
                        tx.execute(
                            "UPDATE community_posts
                             SET is_removed = 1,
                                 removed_reason = ?1,
                                 moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 updated_at_ms = ?4
                             WHERE post_id = ?5",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                now_ms,
                                tid,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.author_user_id = resolve_community_actor_owner_uid(tx, &actor_id);
                        out.community_id = comm_id;
                    }
                }
                ModerationContentDomain::CodeScene => {
                    let row: Option<(String, i64)> = tx
                        .query_row(
                            "SELECT id, owner_user_id FROM fabushi_code_scenes
                             WHERE id = ?1 OR slug = ?1 LIMIT 1",
                            params![tid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_db()?;
                    if let Some((canonical_id, owner_uid)) = row {
                        tx.execute(
                            "UPDATE fabushi_code_scenes
                             SET moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 deleted_at_ms = COALESCE(deleted_at_ms, ?4),
                                 updated_at_ms = ?4
                             WHERE id = ?5",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                now_ms,
                                canonical_id,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.canonical_target_id = canonical_id;
                        out.author_user_id = (owner_uid > 0).then_some(owner_uid);
                    }
                }
                ModerationContentDomain::MarketplaceApp => {
                    let row: Option<(String, Option<i64>)> = tx
                        .query_row(
                            "SELECT app_id, publisher_user_id FROM marketplace_apps
                             WHERE app_id = ?1 OR slug = ?1 LIMIT 1",
                            params![tid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_db()?;
                    if let Some((canonical_id, pub_uid)) = row {
                        tx.execute(
                            "UPDATE marketplace_apps
                             SET moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 visibility = 'private'
                             WHERE app_id = ?4",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                canonical_id,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.canonical_target_id = canonical_id;
                        out.author_user_id = pub_uid.filter(|&u| u > 0);
                    }
                }
                ModerationContentDomain::AutomationApp => {
                    let row: Option<(String, i64)> = tx
                        .query_row(
                            "SELECT app_id, author_user_id FROM automation_apps
                             WHERE app_id = ?1 OR slug = ?1 LIMIT 1",
                            params![tid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_db()?;
                    if let Some((canonical_id, author_uid)) = row {
                        tx.execute(
                            "UPDATE automation_apps
                             SET is_published = 0,
                                 moderation_status = 'taken_down',
                                 moderation_summary = ?1,
                                 moderation_model = ?2,
                                 moderation_sha256 = ?3,
                                 updated_at_ms = ?4
                             WHERE app_id = ?5",
                            params![
                                reason_summary,
                                verdict.model_id,
                                verdict.content_sha256,
                                now_ms,
                                canonical_id,
                            ],
                        )
                        .map_db()?;
                        out.applied = true;
                        out.canonical_target_id = canonical_id;
                        out.author_user_id = (author_uid > 0).then_some(author_uid);
                    }
                }
            }
            Ok(out)
        })
    }

    /// Stamps AI moderation metadata onto an already-persisted `community_posts` row.
    pub fn stamp_community_post_moderation(
        &self,
        post_id: &str,
        visibility: ContentVisibility,
        verdict: &ModerationVerdictDto,
    ) -> Result<()> {
        let summary = if verdict.summary_zh.trim().is_empty() {
            verdict.summary_en.as_str()
        } else {
            verdict.summary_zh.as_str()
        };
        self.pool.with_writer(|conn| {
            conn.execute(
                "UPDATE community_posts
                 SET visibility = ?1,
                     moderation_status = ?2,
                     moderation_summary = ?3,
                     moderation_model = ?4,
                     moderation_sha256 = ?5
                 WHERE post_id = ?6",
                params![
                    visibility.as_str(),
                    verdict.outcome.as_str(),
                    summary,
                    verdict.model_id,
                    verdict.content_sha256,
                    post_id,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    /// Stamps AI moderation metadata onto an already-persisted `automation_apps` row.
    pub fn stamp_automation_app_moderation(
        &self,
        app_id: &str,
        verdict: &ModerationVerdictDto,
    ) -> Result<()> {
        let summary = if verdict.summary_zh.trim().is_empty() {
            verdict.summary_en.as_str()
        } else {
            verdict.summary_zh.as_str()
        };
        self.pool.with_writer(|conn| {
            conn.execute(
                "UPDATE automation_apps
                 SET moderation_status = ?1,
                     moderation_summary = ?2,
                     moderation_model = ?3,
                     moderation_sha256 = ?4
                 WHERE app_id = ?5",
                params![
                    verdict.outcome.as_str(),
                    summary,
                    verdict.model_id,
                    verdict.content_sha256,
                    app_id,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    /// Updates visibility + AI moderation metadata for a `fabushi_moments_posts` row (owner only).
    pub fn update_moment_visibility(
        &self,
        moment_id: &str,
        owner_user_id: i64,
        visibility: ContentVisibility,
        verdict: Option<&ModerationVerdictDto>,
        now_ms: i64,
    ) -> Result<bool> {
        let mod_status = verdict
            .map(|v| v.outcome.as_str())
            .unwrap_or(if visibility.is_private() {
                "private_exempt"
            } else {
                "approved"
            });
        let mod_summary = verdict.map(|v| {
            if v.summary_zh.trim().is_empty() {
                v.summary_en.as_str()
            } else {
                v.summary_zh.as_str()
            }
        });
        let mod_model = verdict.map(|v| v.model_id.as_str());
        let mod_sha = verdict.map(|v| v.content_sha256.as_str());
        self.pool.with_writer(|conn| {
            let changed = conn
                .execute(
                    "UPDATE fabushi_moments_posts
                     SET visibility = ?1,
                         moderation_status = ?2,
                         moderation_summary = COALESCE(?3, moderation_summary),
                         moderation_model = COALESCE(?4, moderation_model),
                         moderation_sha256 = COALESCE(?5, moderation_sha256),
                         updated_at_ms = ?6
                     WHERE id = ?7 AND owner_user_id = ?8 AND deleted_at_ms IS NULL",
                    params![
                        visibility.as_str(),
                        mod_status,
                        mod_summary,
                        mod_model,
                        mod_sha,
                        now_ms,
                        moment_id,
                        owner_user_id,
                    ],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    /// Updates visibility + AI moderation metadata for a `fabushi_shop_goods` row (owner only).
    pub fn update_shop_goods_visibility(
        &self,
        goods_id: &str,
        owner_user_id: i64,
        visibility: ContentVisibility,
        verdict: Option<&ModerationVerdictDto>,
        now_ms: i64,
    ) -> Result<bool> {
        let mod_status = verdict
            .map(|v| v.outcome.as_str())
            .unwrap_or(if visibility.is_private() {
                "private_exempt"
            } else {
                "approved"
            });
        let mod_summary = verdict.map(|v| {
            if v.summary_zh.trim().is_empty() {
                v.summary_en.as_str()
            } else {
                v.summary_zh.as_str()
            }
        });
        let mod_model = verdict.map(|v| v.model_id.as_str());
        let mod_sha = verdict.map(|v| v.content_sha256.as_str());
        self.pool.with_writer(|conn| {
            let changed = conn
                .execute(
                    "UPDATE fabushi_shop_goods
                     SET visibility = ?1,
                         moderation_status = ?2,
                         moderation_summary = COALESCE(?3, moderation_summary),
                         moderation_model = COALESCE(?4, moderation_model),
                         moderation_sha256 = COALESCE(?5, moderation_sha256),
                         updated_at_ms = ?6
                     WHERE id = ?7 AND owner_user_id = ?8 AND deleted_at_ms IS NULL",
                    params![
                        visibility.as_str(),
                        mod_status,
                        mod_summary,
                        mod_model,
                        mod_sha,
                        now_ms,
                        goods_id,
                        owner_user_id,
                    ],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    /// Updates visibility + AI moderation metadata for a `fabushi_code_scenes` row (owner only).
    pub fn update_code_scene_visibility(
        &self,
        scene_id: &str,
        owner_user_id: i64,
        visibility: ContentVisibility,
        verdict: Option<&ModerationVerdictDto>,
        now_ms: i64,
    ) -> Result<bool> {
        let mod_status = verdict
            .map(|v| v.outcome.as_str())
            .unwrap_or(if visibility.is_private() {
                "private_exempt"
            } else {
                "approved"
            });
        let mod_summary = verdict.map(|v| {
            if v.summary_zh.trim().is_empty() {
                v.summary_en.as_str()
            } else {
                v.summary_zh.as_str()
            }
        });
        let mod_model = verdict.map(|v| v.model_id.as_str());
        let mod_sha = verdict.map(|v| v.content_sha256.as_str());
        self.pool.with_writer(|conn| {
            let changed = conn
                .execute(
                    "UPDATE fabushi_code_scenes
                     SET visibility = ?1,
                         moderation_status = ?2,
                         moderation_summary = COALESCE(?3, moderation_summary),
                         moderation_model = COALESCE(?4, moderation_model),
                         moderation_sha256 = COALESCE(?5, moderation_sha256),
                         updated_at_ms = ?6
                     WHERE (id = ?7 OR slug = ?7) AND owner_user_id = ?8 AND deleted_at_ms IS NULL",
                    params![
                        visibility.as_str(),
                        mod_status,
                        mod_summary,
                        mod_model,
                        mod_sha,
                        now_ms,
                        scene_id,
                        owner_user_id,
                    ],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }
}
